#!/usr/bin/env python3
"""Build the Lean design models and check the production files generated from them.

The Lean modules in formal/ are design models. Only the files listed in
`generated_outputs` are mechanically tied to them: they are printed by Lean
programs and must match byte for byte. Two small Node programs replay the JS
compatibility host against Lean-computed traces.

Requires Lean/Lake 4.19.0, rustfmt and Node.js.
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
FORMAL = ROOT / "formal"
ESCAPES = re.compile(r"\b(sorry|admit|axiom|native_decide|unsafe|implemented_by|skipKernelTC)\b")


def run(command: list[str], *, input_text: str | None = None) -> str:
    result = subprocess.run(command, cwd=FORMAL, capture_output=True, text=True, input=input_text)
    if result.returncode:
        raise RuntimeError(f"command failed: {' '.join(command)}\n{result.stdout}{result.stderr}")
    return result.stdout


def strip_comments(text: str) -> str:
    """Remove nested Lean block comments and line comments."""
    result, depth, i = [], 0, 0
    while i < len(text):
        if text.startswith("/-", i):
            depth, i = depth + 1, i + 2
        elif depth and text.startswith("-/", i):
            depth, i = depth - 1, i + 2
        elif depth:
            i += 1
        elif text.startswith("--", i):
            end = text.find("\n", i)
            i = len(text) if end < 0 else end
        else:
            result.append(text[i])
            i += 1
    return "".join(result)


def check_no_escapes() -> None:
    for path in sorted(FORMAL.glob("*.lean")):
        found = ESCAPES.search(strip_comments(path.read_text()))
        if found:
            raise RuntimeError(f"proof escape in {path.name}: {found.group(0)}")


def generated_outputs(lake: str, rustfmt: str) -> dict[Path, str]:
    def lean(*args: str) -> str:
        return run([lake, "env", "lean", "--run", *args])

    def fmt(source: str) -> str:
        return run([rustfmt, "--edition=2024", "--emit=stdout"], input_text=source)

    host = "GenerateHostContracts.lean"
    return {
        ROOT / "crates/cordis/src/lifecycle_generated.rs": fmt(lean("Generate.lean", "rust")),
        ROOT / "hosts/cordis-compat-node/src/event-dispatch.mjs": lean(host, "events"),
        ROOT / "crates/cordis-artifact/src/manifest_policy.rs": fmt(lean(host, "manifest")),
        ROOT / "plugins/mcp/src/sum.rs": fmt(lean(host, "sum")),
        ROOT / "plugins/mcp/tests/sum-cases.json": json.dumps(
            json.loads(lean(host, "sum-cases")), ensure_ascii=False, indent=2) + "\n",
    }


def check_compat_trace(lake: str, node: str, vectors: str, program: str) -> None:
    expected = run([lake, "env", "lean", "--run", vectors]).splitlines()
    observed = run([node, "--unhandled-rejections=strict", program]).splitlines()
    if observed != expected:
        raise RuntimeError(f"{program} differs from {vectors}: expected {expected}, observed {observed}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lake", default="lake")
    parser.add_argument("--rustfmt", default="rustfmt")
    parser.add_argument("--node", default="node")
    parser.add_argument("--write-generated", action="store_true", help="rewrite the generated production files")
    args = parser.parse_args()
    try:
        check_no_escapes()
        run([args.lake, "build"])
        stale = []
        for path, content in generated_outputs(args.lake, args.rustfmt).items():
            if args.write_generated:
                path.write_text(content)
            elif path.read_text() != content:
                stale.append(str(path.relative_to(ROOT)))
        if stale:
            raise RuntimeError(f"generated files differ from Lean (run with --write-generated): {stale}")
        check_compat_trace(args.lake, args.node, "CompatEffectVectors.lean", "compat_effect_probe.mjs")
        check_compat_trace(args.lake, args.node, "CompatEventVectors.lean", "compat_event_probe.mjs")
    except (RuntimeError, OSError) as error:
        print(f"semantic verification failed: {error}", file=sys.stderr)
        return 1
    print("Lean models build; generated files and JS compatibility traces match.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
