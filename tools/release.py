import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import struct
import subprocess
import sys
import tarfile
import time
import tomllib
import zipfile

from build_paths import build_environment


ROOT = Path(__file__).resolve().parent.parent

SUPPORTED_TARGETS = (
    "aarch64-apple-darwin",
    "x86_64-unknown-linux-gnu",
    "x86_64-pc-windows-msvc",
)

PACKAGES = [
    "cordis-runtime",
    "cordis-host",
    "cordis-dev",
    "cordis-http",
    "kv-mem",
    "cordis-secrets",
    "console-log",
    "cordis-watch",
    "cordis-window",
]

NATIVE_PLUGINS = (
    "cordis_http",
    "kv_mem",
    "cordis_secrets",
    "console_log",
    "cordis_watch",
)


def detect_target() -> str:
    machine = platform.machine().lower()
    if sys.platform == "darwin" and machine in ("arm64", "aarch64"):
        return "aarch64-apple-darwin"
    if sys.platform.startswith("linux") and machine in ("x86_64", "amd64"):
        return "x86_64-unknown-linux-gnu"
    if sys.platform == "win32" and machine in ("amd64", "x86_64"):
        return "x86_64-pc-windows-msvc"
    raise RuntimeError(f"不支持自动识别当前主机目标：{sys.platform} / {machine}")


def library_filename(stem: str, target: str) -> str:
    if target == "aarch64-apple-darwin":
        return f"lib{stem}.dylib"
    if target == "x86_64-unknown-linux-gnu":
        return f"lib{stem}.so"
    if target == "x86_64-pc-windows-msvc":
        return f"{stem}.dll"
    raise RuntimeError(f"未知发布目标：{target}")


def executable_filename(name: str, target: str) -> str:
    if target == "x86_64-pc-windows-msvc" and not name.endswith(".exe"):
        return f"{name}.exe"
    return name


def program_map(target: str, include_window: bool = True) -> dict[str, str]:
    programs = {
        executable_filename("cordis", target): f"bin/{executable_filename('cordis', target)}",
        executable_filename("cordis-host", target): f"bin/{executable_filename('cordis-host', target)}",
        executable_filename("cordis-dev", target): f"bin/{executable_filename('cordis-dev', target)}",
    }
    for stem in NATIVE_PLUGINS:
        filename = library_filename(stem, target)
        programs[filename] = f"plugins/{filename}"
    if include_window:
        window_exe = executable_filename("cordis-window", target)
        programs[window_exe] = f"plugins/window/{window_exe}"
    return programs


def build(evidence: Path, target: str, include_window: bool = True) -> tuple[Path, dict]:
    """ADR-0036：使用当前源码与共享编译目录，映射编译器保留的本机路径。"""
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    environment = os.environ.copy()
    environment.update(build_environment(ROOT, target=target))
    environment["CORDIS_SOURCE_REVISION"] = revision
    tmp_dir = ROOT / "target/tmp"
    tmp_dir.mkdir(parents=True, exist_ok=True)
    if target != "x86_64-pc-windows-msvc":
        environment["TMPDIR"] = str(tmp_dir)
    target_root = Path(environment.get("CARGO_TARGET_DIR", ROOT / "target")) / "shared"
    packages = PACKAGES if include_window else [p for p in PACKAGES if p != "cordis-window"]
    command = ["cargo", "build", "--locked", "--release", "--target-dir", str(target_root)]
    for package in packages:
        command.extend(["-p", package])
    started = time.monotonic()
    with (evidence / "build.log").open("w", encoding="utf-8") as log:
        subprocess.run(command, cwd=ROOT, env=environment, stdout=log, stderr=subprocess.STDOUT, check=True)
    return target_root / "release", {"revision": revision, "target": target, "build_seconds": time.monotonic() - started}


def render_release_config(target: str) -> str:
    http_lib = library_filename("cordis_http", target)
    return (
        "[runtime]\n"
        'plugin_dir = ".cordis/plugins"\n'
        'source_dirs = ["plugins"]\n'
        "checkpoint_ms = 1000\n\n"
        "[instance.http]\n"
        f'plugin = "{http_lib}"\n'
        'component = "http"\n'
        "forwarder = true\n"
        'config = { listen = "127.0.0.1:8080" }\n'
    )


def stage(artifacts: Path, package: Path, version: str, target: str, archive_name: str, include_window: bool = True) -> None:
    """发布目录按显式清单复制程序，应用配置使用相对路径。"""
    for name, relative in program_map(target, include_window).items():
        destination = package / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(artifacts / name, destination)
    if include_window:
        manifest_src = (ROOT / "plugins/window/cordis-plugin.toml").read_text(encoding="utf-8")
        if target == "x86_64-pc-windows-msvc":
            manifest_src = manifest_src.replace('"./cordis-window"', '"./cordis-window.exe"')
        (package / "plugins/window/cordis-plugin.toml").write_text(manifest_src, encoding="utf-8")
    shutil.copy2(ROOT / "LICENSE", package / "LICENSE")
    template = (ROOT / "tools/release/README.md").read_text(encoding="utf-8")
    readme = (
        template.replace("{{version}}", version)
        .replace("{{target}}", target)
        .replace("{{archive}}", archive_name)
        .replace("{{components}}", component_versions())
    )
    (package / "README.md").write_text(readme, encoding="utf-8")
    (package / "cordis.toml").write_text(render_release_config(target), encoding="utf-8")


def component_versions() -> str:
    """ADR-0047：发行组合保留各包独立版本，表格从对应包的版本声明生成。"""
    workspace = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    typescript_version = json.loads((ROOT / "sdks/typescript/cordis-sdk/package.json").read_text(encoding="utf-8"))["version"]
    web_version = json.loads((ROOT / "sdks/typescript/cordis-web/package.json").read_text(encoding="utf-8"))["version"]
    rows = []
    for label, directory in [
        ("cordis", "crates/cordis-runtime"),
        ("cordis-host", "crates/cordis-host"),
        ("cordis-dev", "crates/cordis-dev"),
        ("Rust SDK", "crates/cordis-sdk"),
        ("cordis-types", "crates/cordis-types"),
        ("cordis-supervisor", "crates/cordis-supervisor"),
        ("cordis-routing", "crates/cordis-routing"),
        ("cordis-process", "crates/cordis-process"),
        ("cordis-testkit", "crates/cordis-testkit"),
        ("HTTP", "plugins/http"),
        ("kv-mem", "plugins/kv-mem"),
        ("console-log", "plugins/console-log"),
        ("watch", "plugins/watch"),
        ("window", "plugins/window"),
        ("secrets", "plugins/secrets"),
    ]:
        value = tomllib.loads((ROOT / directory / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
        version = workspace if isinstance(value, dict) else value
        if label == "HTTP":
            version += f"（内置网页 SDK {web_version}）"
        rows.append((label, version))
    rows.extend([
        ("Python SDK", tomllib.loads((ROOT / "sdks/python/pyproject.toml").read_text(encoding="utf-8"))["project"]["version"]),
        ("TypeScript SDK", typescript_version),
        ("网页宿主", web_version),
        ("ABI", "v1.2"),
        ("UP/1", "1"),
    ])
    return "| 组件 | 版本 |\n|---|---|\n" + "\n".join(f"| {name} | {version} |" for name, version in rows)


def privacy_patterns(target: str, env: dict[str, str] | None = None) -> list[tuple[str, bytes]]:
    env = env if env is not None else os.environ
    if target == "x86_64-pc-windows-msvc":
        home = env.get("USERPROFILE") or env.get("HOME") or ""
        username = env.get("USERNAME") or ""
        if not home or not username:
            raise RuntimeError("Windows 路径隐私检查需要 USERPROFILE 与 USERNAME")
        patterns = [("HOME", home.encode("utf-8"))]
        forward = home.replace("\\", "/")
        if forward != home:
            patterns.append(("HOME_POSIX", forward.encode("utf-8")))
        if len(username) >= 4:
            patterns.append(("username", username.encode("utf-8")))
        else:
            patterns.append(("username_win_seg", f"\\{username}\\".encode("utf-8")))
            patterns.append(("username_posix_seg", f"/{username}/".encode("utf-8")))
        return patterns
    home = env.get("HOME") or ""
    username = env.get("USER") or subprocess.check_output(["id", "-un"], text=True).strip()
    if not home or not username:
        raise RuntimeError("路径隐私检查需要 HOME 与用户名")
    return [("HOME", home.encode("utf-8")), ("username", username.encode("utf-8"))]


def check_binary_architecture(binary: Path, target: str) -> str:
    data = binary.read_bytes()
    if target == "aarch64-apple-darwin":
        architecture = subprocess.check_output(["lipo", "-archs", str(binary)], text=True).strip()
        if architecture != "arm64":
            raise RuntimeError(f"发布架构应为 arm64：{binary} 为 {architecture}")
        return architecture
    if target == "x86_64-unknown-linux-gnu":
        if len(data) < 20 or data[:4] != b"\x7fELF":
            raise RuntimeError(f"不是有效 ELF 文件：{binary}")
        ei_class = data[4]
        ei_data = data[5]
        if ei_class != 2 or ei_data != 1:
            raise RuntimeError(f"发布架构应为 64 位小端 ELF：{binary}")
        e_machine = struct.unpack_from("<H", data, 18)[0]
        if e_machine != 62:
            raise RuntimeError(f"发布架构应为 x86_64 (62)：{binary} 为 {e_machine}")
        return "x86_64"
    if target == "x86_64-pc-windows-msvc":
        if len(data) < 64 or data[:2] != b"MZ":
            raise RuntimeError(f"不是有效 PE 文件：{binary}")
        pe_offset = struct.unpack_from("<I", data, 60)[0]
        if len(data) < pe_offset + 6 or data[pe_offset : pe_offset + 4] != b"PE\x00\x00":
            raise RuntimeError(f"PE 签名缺失：{binary}")
        machine = struct.unpack_from("<H", data, pe_offset + 4)[0]
        if machine != 0x8664:
            raise RuntimeError(f"发布架构应为 x86_64 (0x8664)：{binary} 为 {hex(machine)}")
        return "x86_64"
    raise RuntimeError(f"未知发布目标：{target}")


def inspect(package: Path, evidence: Path, target: str, include_window: bool = True) -> list[dict]:
    """发布隐私约束：完整文件字节匹配构建账户路径，命中时停止装包。"""
    records = []
    patterns = privacy_patterns(target)
    signatures_path = evidence / "signatures.log"
    with signatures_path.open("w", encoding="utf-8") as signatures:
        for relative in program_map(target, include_window).values():
            binary = package / relative
            signature_state = "unsigned"
            if target == "aarch64-apple-darwin":
                subprocess.run(["codesign", "--force", "--sign", "-", str(binary)], stdout=signatures, stderr=signatures, check=True)
                subprocess.run(["codesign", "--verify", "--strict", str(binary)], stdout=signatures, stderr=signatures, check=True)
                signature_state = "valid"
            contents = binary.read_bytes()
            counts = {label: contents.count(needle) for label, needle in patterns}
            (evidence / (binary.name + ".path-matches.txt")).write_text(json.dumps(counts) + "\n", encoding="utf-8")
            if any(counts.values()):
                raise RuntimeError(f"路径信息检查失败：{relative} -> {counts}")
            architecture = check_binary_architecture(binary, target)
            records.append({
                "file": relative,
                "architecture": architecture,
                "path_matches": 0,
                "signature": signature_state,
            })
    return records


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def write_checksum(archive: Path) -> tuple[str, Path]:
    digest = sha256_file(archive)
    checksum_path = archive.with_name(archive.name + ".sha256")
    checksum_path.write_text(f"{digest}  {archive.name}\n", encoding="utf-8")
    return digest, checksum_path


def merge_checksums(directory: Path, output: Path) -> Path:
    lines = []
    for item in sorted(directory.glob("*.sha256")):
        text = item.read_text(encoding="utf-8").strip()
        if text:
            lines.append(text)
    if not lines:
        for ext in ("*.tar.gz", "*.zip"):
            for archive in sorted(directory.glob(ext)):
                lines.append(f"{sha256_file(archive)}  {archive.name}")
    if not lines:
        raise RuntimeError(f"目录中未找到归档或校验文件：{directory}")
    output.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return output


def archive_package(package: Path, archive: Path, target: str) -> None:
    """发布存档使用中性属主，成员范围来自已装配的发布目录。"""
    if target == "x86_64-pc-windows-msvc":
        with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as zf:
            for item in sorted(package.rglob("*")):
                if item.is_dir():
                    continue
                arcname = f"{package.name}/{item.relative_to(package).as_posix()}"
                info = zipfile.ZipInfo(arcname, date_time=(2026, 1, 1, 0, 0, 0))
                info.compress_type = zipfile.ZIP_DEFLATED
                info.external_attr = 0o100644 << 16
                zf.writestr(info, item.read_bytes())
        return

    def neutral_owner(info: tarfile.TarInfo) -> tarfile.TarInfo:
        info.uid = info.gid = 0
        info.uname = info.gname = "root"
        info.pax_headers = {}
        return info

    with tarfile.open(archive, "w:gz") as output:
        output.add(package, arcname=package.name, filter=neutral_owner)


def main() -> None:
    parser = argparse.ArgumentParser(description="构建并装配三端发布包，保存路径检查、架构验证、签名与 SHA-256 校验记录。")
    parser.add_argument("version", nargs="?", help="发行版本号（例如 v0.3.2）")
    parser.add_argument("--target", choices=SUPPORTED_TARGETS, help="目标平台三元组，默认自动识别当前主机")
    parser.add_argument("--no-window", action="store_true", help="跳过桌面窗口插件（用于无图形依赖的 Linux 最小构建）")
    parser.add_argument("--checksums", type=Path, help="合并指定目录内的 .sha256 或发布归档为 SHA256SUMS.txt")
    parser.add_argument("--output", type=Path, help="与 --checksums 配合指定输出清单路径")
    options = parser.parse_args()

    if options.checksums:
        output = options.output or (options.checksums / "SHA256SUMS.txt")
        print(merge_checksums(options.checksums, output))
        return

    if not options.version:
        parser.error("需要提供版本号，或使用 --checksums")

    target = options.target or detect_target()
    include_window = not options.no_window
    name = f"cordis-{options.version}-{target}"
    extension = ".zip" if target == "x86_64-pc-windows-msvc" else ".tar.gz"
    archive_name = name + extension
    work = ROOT / "target/releases" / options.version / target
    if work.exists():
        shutil.rmtree(work)
    evidence = work / "evidence"
    evidence.mkdir(parents=True, exist_ok=True)
    artifacts, result = build(evidence, target, include_window=include_window)
    package = work / "package" / name
    package.mkdir(parents=True)
    stage(artifacts, package, options.version, target, archive_name, include_window=include_window)
    result["binaries"] = inspect(package, evidence, target, include_window=include_window)
    archive = work / archive_name
    archive_package(package, archive, target)
    digest, checksum_path = write_checksum(archive)
    result.update({
        "version": options.version,
        "target": target,
        "asset": archive.name,
        "bytes": archive.stat().st_size,
        "sha256": digest,
        "checksum_file": checksum_path.name,
    })
    (evidence / "package.json").write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(archive)


if __name__ == "__main__":
    main()
