import hashlib
import os
from pathlib import Path
import struct
import subprocess
import sys
import tarfile
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import release  # noqa: E402


ROOT = Path(__file__).resolve().parent.parent.parent


class ReleaseToolingTests(unittest.TestCase):
    def test_program_map_includes_required_plugins_across_targets(self):
        for target, lib_ext, exe_ext in [
            ("aarch64-apple-darwin", ".dylib", ""),
            ("x86_64-unknown-linux-gnu", ".so", ""),
            ("x86_64-pc-windows-msvc", ".dll", ".exe"),
        ]:
            mapping = release.program_map(target)
            prefix = "" if target == "x86_64-pc-windows-msvc" else "lib"
            self.assertIn(f"cordis{exe_ext}", mapping)
            self.assertIn(f"cordis-host{exe_ext}", mapping)
            self.assertIn(f"cordis-dev{exe_ext}", mapping)
            for plugin in ("cordis_http", "kv_mem", "cordis_secrets", "console_log", "cordis_watch"):
                self.assertIn(f"{prefix}{plugin}{lib_ext}", mapping)
            self.assertIn(f"cordis-window{exe_ext}", mapping)

    def test_elf_and_pe_architecture_validators(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            elf_x64 = tmp_path / "sample.elf"
            elf_header = bytearray(64)
            elf_header[0:4] = b"\x7fELF"
            elf_header[4] = 2
            elf_header[5] = 1
            struct.pack_into("<H", elf_header, 18, 62)
            elf_x64.write_bytes(elf_header)
            self.assertEqual(release.check_binary_architecture(elf_x64, "x86_64-unknown-linux-gnu"), "x86_64")

            struct.pack_into("<H", elf_header, 18, 183)  # aarch64
            elf_arm = tmp_path / "arm.elf"
            elf_arm.write_bytes(elf_header)
            with self.assertRaises(RuntimeError):
                release.check_binary_architecture(elf_arm, "x86_64-unknown-linux-gnu")

            pe_x64 = tmp_path / "sample.exe"
            pe_data = bytearray(128)
            pe_data[0:2] = b"MZ"
            struct.pack_into("<I", pe_data, 60, 64)
            pe_data[64:68] = b"PE\x00\x00"
            struct.pack_into("<H", pe_data, 68, 0x8664)
            pe_x64.write_bytes(pe_data)
            self.assertEqual(release.check_binary_architecture(pe_x64, "x86_64-pc-windows-msvc"), "x86_64")

            struct.pack_into("<H", pe_data, 68, 0x014C)  # x86
            pe_x86 = tmp_path / "x86.exe"
            pe_x86.write_bytes(pe_data)
            with self.assertRaises(RuntimeError):
                release.check_binary_architecture(pe_x86, "x86_64-pc-windows-msvc")

    def test_windows_short_username_privacy_patterns(self):
        patterns = dict(
            release.privacy_patterns(
                "x86_64-pc-windows-msvc",
                env={"USERPROFILE": r"C:\Users\pc", "USERNAME": "pc"},
            )
        )
        self.assertEqual(patterns["HOME"], br"C:\Users\pc")
        self.assertEqual(patterns["HOME_POSIX"], b"C:/Users/pc")
        self.assertEqual(patterns["username_win_seg"], br"\pc\\".rstrip(b"\\") + b"\\")
        self.assertNotIn("username", patterns)
        # x86_64-pc-windows-msvc must not trigger false positive on short username "pc"
        triple_bytes = b"x86_64-pc-windows-msvc"
        self.assertEqual(sum(triple_bytes.count(needle) for needle in patterns.values()), 0)

    def test_checksum_write_and_merge(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            a = tmp_path / "cordis-v0.3.2-aarch64-apple-darwin.tar.gz"
            b = tmp_path / "cordis-v0.3.2-x86_64-pc-windows-msvc.zip"
            a.write_bytes(b"darwin-archive")
            b.write_bytes(b"windows-archive")
            digest_a, _ = release.write_checksum(a)
            digest_b, _ = release.write_checksum(b)
            merged = release.merge_checksums(tmp_path, tmp_path / "SHA256SUMS.txt")
            lines = merged.read_text(encoding="utf-8").strip().splitlines()
            self.assertEqual(lines, [f"{digest_a}  {a.name}", f"{digest_b}  {b.name}"])

    @unittest.skipIf(sys.platform == "win32", "POSIX installer test runs on Unix")
    def test_unix_install_script_verifies_checksum_and_installs(self):
        target = release.detect_target()
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            pkg_name = f"cordis-v0.0.0-test-{target}"
            pkg_dir = tmp_path / pkg_name
            (pkg_dir / "bin").mkdir(parents=True)
            (pkg_dir / "plugins").mkdir(parents=True)
            for name in ("cordis", "cordis-host", "cordis-dev"):
                script = pkg_dir / "bin" / name
                script.write_text(f"#!/usr/bin/env sh\necho '{name} test-ok'\n", encoding="utf-8")
                script.chmod(0o755)
            (pkg_dir / "cordis.toml").write_text("# default release config\n", encoding="utf-8")
            archive = tmp_path / f"{pkg_name}.tar.gz"
            release.archive_package(pkg_dir, archive, target)
            release.write_checksum(archive)

            install_dir = tmp_path / "installed"
            result = subprocess.run(
                [
                    "sh",
                    str(ROOT / "scripts/install.sh"),
                    "--version",
                    "v0.0.0-test",
                    "--dir",
                    str(install_dir),
                    "--base-url",
                    f"file://{tmp_path}",
                    "--no-modify-path",
                ],
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertIn("cordis test-ok", result.stdout)
            self.assertIn("cordis-dev test-ok", result.stdout)
            self.assertTrue((install_dir / "bin/cordis").is_file())
            self.assertEqual(
                (install_dir / "cordis.toml").read_text(encoding="utf-8"),
                "# default release config\n",
            )

            # Re-installing into the same directory must preserve customized cordis.toml
            custom_config = "# user custom config\n[runtime]\ncheckpoint_ms = 5000\n"
            (install_dir / "cordis.toml").write_text(custom_config, encoding="utf-8")
            upgrade = subprocess.run(
                [
                    "sh",
                    str(ROOT / "scripts/install.sh"),
                    "--version",
                    "v0.0.0-test",
                    "--dir",
                    str(install_dir),
                    "--base-url",
                    f"file://{tmp_path}",
                    "--no-modify-path",
                ],
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertIn("Preserving existing", upgrade.stdout)
            self.assertEqual(
                (install_dir / "cordis.toml").read_text(encoding="utf-8"),
                custom_config,
            )

            # Corrupt checksum must fail before extraction
            checksum_file = tmp_path / f"{pkg_name}.tar.gz.sha256"
            checksum_file.write_text(f"{'0' * 64}  {archive.name}\n", encoding="utf-8")
            bad_dir = tmp_path / "bad-install"
            bad = subprocess.run(
                [
                    "sh",
                    str(ROOT / "scripts/install.sh"),
                    "--version",
                    "v0.0.0-test",
                    "--dir",
                    str(bad_dir),
                    "--base-url",
                    f"file://{tmp_path}",
                    "--no-modify-path",
                ],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(bad.returncode, 0)
            self.assertFalse((bad_dir / "bin/cordis").exists())


if __name__ == "__main__":
    unittest.main()
