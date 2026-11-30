from collections import Counter
import json
from pathlib import Path
import subprocess


def workspace(root):
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version=1"], cwd=root))
    members = set(metadata["workspace_members"])
    packages = {Path(p["manifest_path"]).parent.resolve(): p for p in metadata["packages"] if p["id"] in members}
    if {p["id"] for p in packages.values()} != members:
        raise ValueError("Cargo 工作区成员清单不完整")
    rows, edges = [], set()
    for directory, package in sorted(packages.items()):
        path = directory.relative_to(root)
        name = package["name"]
        rows.append({"name": name, "manifest": (path / "Cargo.toml").as_posix(),
                     "framework": path.parts[0] == "crates", "published": package["publish"] != [],
                     "production": name != "cordis-testkit"})
        for dependency in package["dependencies"]:
            if dependency["kind"] == "dev" or "path" not in dependency:
                continue
            target = Path(dependency["path"]).resolve()
            if target not in packages:
                raise ValueError(f"{name} 的本地生产依赖位于工作区成员之外：{target}")
            edges.add((name, packages[target]["name"]))
    return {"members": rows, "edges": sorted(edges)}


def graph_certificate(graph, destination):
    members = graph["members"]
    ordinal = {p["name"]: i for i, p in enumerate(members)}
    edges = [(ordinal[a], ordinal[b]) for a, b in graph["edges"]]
    lines = ["import WorkspaceGraph", "open Cordis.WorkspaceGraph",
             f"abbrev P := Fin {len(members)}",
             "def edges : List (P × P) := [" + ", ".join(f"({a},{b})" for a, b in edges) + "]"]
    for policy in ("framework", "published", "production"):
        flags = ", ".join(str(p[policy]).lower() for p in members)
        lines.extend([f"def {policy} (p : P) : Bool := (#v[{flags}]).get p",
                      f"example (a b : P) (start : {policy} a = true) (path : Reach edges a b) : {policy} b = true :=",
                      f"  internal_paths_stay_inside (by decide : closed edges {policy} = true) start path"])
    destination.write_text("\n".join(lines) + "\n")


def file_role(path):
    parts = path.parts
    top = parts[0]
    if top == "formal":
        return "formal"
    if top in {"docs", "skills"} or path.suffix == ".md":
        return "documentation"
    if ({"tests", "fixtures", "fuzz", "benchmarks", "benches"} & set(parts) or
            parts[:2] == ("crates", "cordis-testkit") or path.name in {"tests.rs", "testing.rs"}):
        return "test_or_benchmark"
    if top == "examples" or "examples" in parts:
        return "example"
    if "templates" in parts:
        return "shipped_template"
    if top in {"tools", "scripts", ".github"} or path.name in {"build.rs", "build.mjs"}:
        return "build_release_or_ci"
    if top in {"crates", "plugins", "hosts", "sdks", "interfaces"}:
        if path.suffix in {".rs", ".py", ".js", ".mjs", ".ts", ".wit", ".html", ".css"}:
            return "product_source_or_interface"
        return "package_metadata_or_asset"
    return "repository_metadata_or_asset"


def repository_files(root):
    names = subprocess.check_output(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"], cwd=root).decode().split("\0")
    return sorted(name for name in set(names) - {""}
                  if (root / name).is_file() or (root / name).is_symlink())


def clean_revision(root):
    dirty = subprocess.check_output(["git", "status", "--porcelain", "--untracked-files=all"], cwd=root)
    if dirty:
        return None
    return subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip()


def project_inventory(root, contracts, generated):
    by_path = {}
    for row in contracts:
        for name in row["production_paths"]:
            by_path.setdefault(name, set()).add(row["domain"])
    roles = Counter()
    components = {}
    for name in repository_files(root):
        path = Path(name)
        role = file_role(path)
        roles[role] += 1
        if role != "product_source_or_interface":
            continue
        parts = path.parts
        depth = 3 if parts[:2] == ("sdks", "typescript") else 2
        owner = "/".join(parts[:depth])
        records = components.setdefault(owner, {})
        records[name] = {"domains": sorted(by_path.get(name, ())), "lean_generated": name in generated}
    records = [row for files in components.values() for row in files.values()]
    return {"repository_files": sum(roles.values()), "roles": dict(sorted(roles.items())),
            "component_count": len(components), "product_files": len(records),
            "files_named_in_contracts": sum(bool(row["domains"]) for row in records),
            "components": components}
