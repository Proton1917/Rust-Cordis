import argparse
from collections import Counter, defaultdict
import json
from pathlib import Path
import re
import subprocess
import sys
import tomllib

import conformance
import conformance_run
from project_proof_scope import clean_revision, file_role, repository_files
from verify_semantics import bridge_contracts, write_evidence


ROOT = Path(__file__).resolve().parents[1]
POLICY = ROOT / "formal/system-obligations.toml"
SEMANTICS = "docs/01-semantics.md"
PROTOCOL = "docs/16-up1-protocol.md"


def required_equal(label, expected, observed):
    expected, observed = set(expected), set(observed)
    missing, extra = sorted(expected - observed), sorted(observed - expected)
    if missing or extra:
        raise ValueError(f"{label}: missing={missing}, unregistered={extra}")


def statements(path, pattern, repeated=False):
    rows = {}
    for number, line in enumerate((ROOT / path).read_text(encoding="utf-8").splitlines(), 1):
        match = re.match(pattern, line)
        if match:
            key = match[1]
            if key in rows and not repeated:
                raise ValueError(f"duplicate {key} at {path}:{number}")
            rows.setdefault(key, []).append({"source": f"{path}:{number}", "statement": line})
    return rows


def implementation_files(names):
    files = {}
    for name in names:
        path = Path(name)
        top = path.parts[0]
        role = file_role(path)
        if top not in {"crates", "plugins", "hosts", "sdks", "interfaces", "scripts", "examples", "tools",
                       "docs", "skills", ".github", ".aoci", ".agents", "benchmarks", "tests", "formal"} and len(path.parts) > 1:
            files[name] = "unclassified_directory"
        elif role in {"test_or_benchmark", "formal", "documentation"}:
            continue
        elif top in {"crates", "plugins", "hosts", "sdks", "interfaces", "scripts", "examples"} or (
            top not in {"tools", "docs", "skills", ".github", ".aoci", ".agents", "benchmarks", "tests"}
            and (path.suffix in {".rs", ".c", ".cpp", ".py", ".js", ".mjs", ".ts", ".wit", ".sh", ".ps1"}
                 or name in {"Cargo.toml", "Cargo.lock", "rust-toolchain.toml"})
        ) or (name.startswith("tools/release/") or name in {
            "tools/release.py", "tools/build_paths.py", "tools/build_paths.rs", "tools/path-remapping.json"
        }):
            files[name] = role
    return files


def service_operations(services):
    operations = {}
    for interface, methods in services.items():
        if not isinstance(methods, dict) or not methods or not all(methods.values()):
            raise ValueError(f"missing operation criteria: {interface}")
        operations.update({f"{interface}/{method}": claim for method, claim in methods.items()})
    return operations


def read_surface(files):
    source = [p for p, role in files.items() if role == "product_source_or_interface"]
    packages = defaultdict(list)
    for p in source:
        if p.endswith(".wit") and "deps" not in Path(p).parts:
            packages[str(Path(p).parent)].append(p)
    inputs = {"rust": [p for p in source if p.endswith(".rs")], "wit": packages}
    result = subprocess.run(["cargo", "run", "--quiet", "--locked", "-p", "cordis-idl",
                             "--example", "verification_surface"], cwd=ROOT, check=True,
                            input=json.dumps(inputs), text=True, stdout=subprocess.PIPE)
    return json.loads(result.stdout)


def check_surface(policy, surface):
    wit = set(service_operations(policy["wit_services"]))
    native_only = set(service_operations(policy["native_services"]))
    if wit & native_only:
        raise ValueError("overlapping WIT and native-only operations")
    required_equal("WIT surface", wit, surface["wit"])
    required_equal("Rust service surface", wit | native_only, surface["native"])
    for key in sorted(wit):
        left, right = surface["wit"][key], surface["native"][key]
        for field in ("asynchronous", "parameters"):
            if left[field] != right[field]:
                raise ValueError(f"{key}: {field}: WIT {left[field]} != Rust {right[field]}")


def read_receipt(path, revision):
    if not path:
        return {}
    report = json.loads(path.read_text(encoding="utf-8"))
    if not revision or report.get("verified_revision") != revision or report.get("status") != "passed":
        raise ValueError(f"expected passed evidence for clean commit {revision}; "
                         f"found {report.get('verified_revision')} ({report.get('status')}) in {path}")
    return report


def model_evidence(contracts, proof):
    rows = {}
    census = {d["name"]: d["module"] for d in proof.get("declaration_audit", []) if d["theorem"]}
    if proof and (proof.get("imported_module_trust_level") != 0 or proof.get("proof_status") != "passed"
                  or proof.get("bridge_contracts") != contracts or "axiom_audit" not in proof["completed_stages"]):
        raise ValueError("formal evidence differs from the current contracts or kernel audit")
    for c in contracts:
        module = c["module"].removesuffix(".lean")
        if proof and any(census.get(t) != module for t in c["theorems"]):
            raise ValueError(f"missing audited theorem in {module}")
        if c["domain"] in rows:
            raise ValueError(f"duplicate bridge domain: {c['domain']}")
        rows[c["domain"]] = {**c, "model_status": "checked" if proof else "awaiting_evidence"}
    return rows


def scenario_evidence(matrix, report):
    selected, excluded = conformance_run.references(matrix)
    if report:
        if report["upstream_revision"] != conformance_run.UPSTREAM_REVISION:
            raise ValueError("upstream revision mismatch")
        required_equal("upstream case evidence", matrix, report["cases"])
    cases = {}
    for key, row in matrix.items():
        receipt = report.get("cases", {}).get(key, {})
        if key in excluded:
            if report and receipt != excluded[key]:
                raise ValueError(f"{key}: exclusion changed")
            cases[key] = excluded[key]
            continue
        reference = selected[key]
        if report and (receipt.get("status") != "passed"
                       or any(receipt.get(k) != v for k, v in reference.items())):
            raise ValueError(f"{key}: missing matching executed test")
        cases[key] = {**reference, "claim": row[2], "upstream_source": row[1],
                      "status": "observed" if report else "awaiting_evidence"}
    return cases


def verified_properties(proof):
    if not proof:
        return set()
    stages = set(proof["completed_stages"])
    counts = proof["source_observation_cases"]
    controls = proof["negative_controls"]
    observed = proof["mcp_http_observations"]
    expected = json.loads((ROOT / "plugins/mcp/tests/sum-cases.json").read_text())
    swap = proof["mcp_replacement_observation"]
    retry = swap["client_retry"]
    writes = [["order-1", "v1"], ["order-2", "v2"]]
    obligations = {
        "lifecycle": {"generation", "compiled_bridge", "negative_controls"} <= stages
                     and counts["lifecycle_decisions"] == proof["compiled_input_cases"] > 0
                     and controls["mutated_rust_branch"] == "rejected",
        "workspace": "workspace_graph" in stages and bool(proof["workspace_dependency_certificate"]["checked_lean"]),
        "compat_dispatch": {"generation", "compat_event_dispatch"} <= stages and counts["compat_event_dispatch"] == 4,
        "mcp_integer": {"generation", "mcp_integer_endpoint"} <= stages
                       and observed == [{"id": x["id"], "sum": x["sum"]} for x in expected]
                       and len(observed) == counts["mcp_integer_endpoint"] > 0,
        "inflight_tool_replacement": swap["replacement"] == "succeeded"
            and swap["old_call"]["result"]["isError"] is True
            and "code 4" in swap["old_call"]["result"]["content"][0]["text"]
            and json.loads(swap["new_call"]["result"]["content"][0]["text"]) == {"formatted": "v2:cordis", "version": "0.2.0"}
            and json.loads(retry["response"]["result"]["content"][0]["text"]) == {"formatted": "v2:before", "version": "0.2.0"}
            and swap["writes"] == writes and retry["writes_after"] == writes + [["order-1", "v2"]],
    }
    for key, met in obligations.items():
        if not met:
            raise ValueError(f"{key}: release criterion lacks required evidence")
    return set(obligations)


def reconcile(requirements, receipts):
    # 每个执行器只为自己实际核对的性质签发结果，逐项比较证据种类。
    for key, kind in receipts.items():
        if key not in requirements or requirements[key]["requires"] != kind:
            raise ValueError(f"unmatched evidence: {key} ({kind})")
    return {key: row for key, row in requirements.items() if key not in receipts}


def inventory(formal_path=None, upstream_path=None):
    policy = tomllib.loads(POLICY.read_text(encoding="utf-8"))
    if policy["version"] != 1 or len(set(policy["protocol_methods"])) != len(policy["protocol_methods"]):
        raise ValueError("unsupported policy version or duplicate UP/1 method")
    revision = clean_revision(ROOT)
    repository = repository_files(ROOT)
    files = implementation_files(repository)
    clauses = statements(SEMANTICS, r"^\|\s*`([A-Z]+-(?:[A-Z]+-)*\d+)`\s*\|")
    required_equal("numbered clauses", {f"{p}-{n}" for p, limit in policy["kernel_clauses"].items()
                                        for n in range(1, limit + 1)}, clauses)
    protocol = statements(PROTOCOL, r"^\|\s*`([a-z_]+)`\s*\|\s*[^|]+?\b(?:request|notification)\b", repeated=True)
    required_equal("UP/1 method rows", policy["protocol_methods"], protocol)
    surface = read_surface(files)
    check_surface(policy, surface)
    proof = read_receipt(formal_path, revision)
    models = model_evidence(bridge_contracts(), proof)
    matrix = conformance.parse_matrix()
    if not upstream_path:
        if subprocess.check_output(["git", "-C", "cordis", "rev-parse", "HEAD"], cwd=ROOT,
                                   text=True).strip() != conformance_run.UPSTREAM_REVISION:
            raise ValueError("expected the pinned upstream checkout")
        required_equal("upstream specification cases", (r[0] for r in conformance.upstream_cases()), matrix)
    cases = scenario_evidence(matrix, read_receipt(upstream_path, revision))
    properties = policy["property"]
    witnessed = verified_properties(proof)
    witnesses = {"lifecycle": "decisions", "workspace": "workspace", "compat_dispatch": "compat_events",
                 "mcp_integer": "mcp_integer", "inflight_tool_replacement": "mcp_replacement"}
    if {k: v["witness"] for k, v in properties.items() if "witness" in v} != witnesses:
        raise ValueError("property criteria and executable witnesses disagree")
    links = defaultdict(list)
    for key, row in properties.items():
        if not all(row.get(f) for f in ("claim", "condition", "accept", "paths")):
            raise ValueError(f"incomplete obligation: {key}")
        for path in row["paths"]:
            if path not in files:
                raise ValueError(f"{key}: missing implementation {path}")
            links[path].append(key)
        required_modules = set(row.get("modules", []))
        if required_modules - {c["module"].removesuffix(".lean") for c in models.values()}:
            raise ValueError(f"{key}: unknown model module")
        row["status"] = "criterion_met" if key in witnessed else "open"

    bridge_links = defaultdict(list)
    for key, row in models.items():
        for path in row["production_paths"]:
            bridge_links[path].append(key)
    requirements = {f"system:{k}": {"requires": "accepted_criterion", **{f: v[f] for f in ("claim", "condition", "accept", "paths")}}
                    for k, v in properties.items()}
    receipts = {f"system:{k}": "accepted_criterion" for k in witnessed}
    spec_evidence = defaultdict(list)
    for key, cells in matrix.items():
        for clause in set(re.findall(r"\b[A-Z]+-(?:[A-Z]+-)*\d+\b", cells[5])) & clauses.keys():
            spec_evidence[clause].append(key)
    for key, locations in clauses.items():
        clauses[key] = {"norm": locations, "scenario_references": spec_evidence[key]}
        requirements[f"clause:{key}"] = {"requires": "clause_refinement", "norm": locations}
    for key, locations in protocol.items():
        requirements[f"protocol:{key}"] = {"requires": "sender_receiver_refinement", "norm": locations}
    behavior = service_operations(policy["native_services"]) | service_operations(policy["wit_services"])
    for key, op in surface["native"].items():
        requirements[f"service:{key}"] = {"requires": "provider_behavior", "accept": behavior[key],
                                          "interface_paths": op["sources"]}
        for path in op["sources"]:
            links[path].append(f"service:{key}")
    for key, op in surface["wit"].items():
        for path in op["sources"]:
            links[path].append(f"service:{key}")
        requirements[f"shape:{key}"] = {"requires": "declaration_agreement", "wit": op, "native": surface["native"][key]}
        receipts[f"shape:{key}"] = "declaration_agreement"
    for key, case in cases.items():
        if case["status"] != "language_specific":
            requirements[f"scenario:{key}"] = {"requires": "executed_case", "accept": case["claim"], "source": case["path"]}
            if case["status"] == "observed":
                receipts[f"scenario:{key}"] = "executed_case"
    for key, model in models.items():
        requirements[f"model:{key}"] = {"requires": "model_theorems", "theorems": model["theorems"],
                                        "assumptions": model["assumptions"]}
        if model["model_status"] == "checked":
            receipts[f"model:{key}"] = "model_theorems"
    sources = {p: {"role": role, "obligations": links[p], "bridge_references": bridge_links[p]}
               for p, role in files.items()}
    unassigned = [p for p, row in sources.items() if not row["obligations"] and not row["bridge_references"]]
    for path, source in sources.items():
        requirements[f"implementation:{path}"] = {"requires": "implementation_scope",
                "accept": "解释该文件参与交付的行为、具体入口及适用条件，将其实现范围逐项对应到已验证义务或明示的环境契约",
                "related": source}
    # 此模块的全部生产函数来自生成器。一个手写调用点关联到同一定理时仍需自己的精化证据。
    generated = "crates/cordis/src/lifecycle_generated.rs"
    if "lifecycle" in witnessed and generated in proof["source_sha256"] and generated in properties["lifecycle"]["paths"]:
        receipts[f"implementation:{generated}"] = "implementation_scope"
    open_items = reconcile(requirements, receipts)
    if (formal_path or upstream_path) and clean_revision(ROOT) != revision:
        raise ValueError("repository changed during evidence reconciliation")
    counts = Counter(k.split(":")[0] for k in requirements)
    remaining = Counter(k.split(":")[0] for k in open_items)
    return {"schema": 1, "revision": revision, "inventory_status": "consistent",
            "system_status": "open" if open_items or unassigned else "closed",
            "properties": properties, "clauses": clauses, "protocol_methods": protocol,
            "operations": surface, "upstream_scenarios": cases, "model_contracts": models,
            "implementation": sources, "unassigned_paths": unassigned, "obligations": requirements,
            "discharged": receipts, "open_obligations": sorted(open_items),
            "outside_implementation": {p: file_role(Path(p)) for p in repository if p not in files},
            "open_by_kind": dict(remaining),
            "by_kind": {k: {"total": n, "met": n - remaining[k], "open": remaining[k]} for k, n in counts.items()}}


def compare(previous, current):
    if previous.get("inventory_status") != "consistent" or previous.get("schema") != current["schema"]:
        raise ValueError("baseline must be a consistent report of the same schema")
    old, new = previous["obligations"], current["obligations"]
    common = old.keys() & new.keys()
    changed = sorted(k for k in common if old[k] != new[k])
    comparable = common - set(changed)
    before, after = set(previous["open_obligations"]), set(current["open_obligations"])
    return {"baseline_revision": previous["revision"], "added": sorted(new.keys() - old.keys()),
            "removed": sorted(old.keys() - new.keys()), "changed": changed,
            "newly_discharged": sorted(comparable & (before - after)), "reopened": sorted(comparable & (after - before))}


def main():
    parser = argparse.ArgumentParser(description="核对系统验证义务、当前证据和实现范围。")
    parser.add_argument("--formal", type=Path)
    parser.add_argument("--upstream-report", type=Path)
    parser.add_argument("--output", type=Path, default=ROOT / "target/system-obligations.json")
    parser.add_argument("--require-closed", action="store_true")
    parser.add_argument("--compare", type=Path, help="比较两个版本的义务，单列撤销和改写的条目")
    args = parser.parse_args()
    if args.output.resolve() in {p.resolve() for p in (args.compare, args.formal, args.upstream_report) if p}:
        parser.error("报告输出和证据输入需要使用不同路径")
    write_evidence(args.output, {"inventory_status": "running", "system_status": "unknown"})
    try:
        result = inventory(args.formal, args.upstream_report)
        if args.compare:
            result["delta"] = compare(json.loads(args.compare.read_text(encoding="utf-8")), result)
    except (ValueError, OSError, TypeError, KeyError, RuntimeError, subprocess.CalledProcessError,
            conformance_run.VerificationError, SystemExit) as problem:
        write_evidence(args.output, {"inventory_status": "failed", "system_status": "unknown", "error": str(problem)})
        print(problem, file=sys.stderr)
        return 1
    write_evidence(args.output, result)
    print(f"inventory={result['inventory_status']} system={result['system_status']} "
          f"open={len(result['open_obligations'])} unassigned_paths={len(result['unassigned_paths'])}")
    return 2 if args.require_closed and result["system_status"] != "closed" else 0


if __name__ == "__main__":
    raise SystemExit(main())
