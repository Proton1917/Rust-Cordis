import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest


ROOT = Path(__file__).resolve().parents[2]


class WebSourcesTest(unittest.TestCase):
    def test_restart_retains_confirmed_web_assets(self):
        target = ROOT / os.environ.get("CARGO_TARGET_DIR", "target")
        subprocess.run(["cargo", "build", "--locked", "-p", "cordis-runtime", "-p", "cordis-host",
                        "-p", "cordis-http", "-p", "kv-mem", "--target-dir", target], cwd=ROOT, check=True)
        core = target / "debug" / ("cordis.exe" if os.name == "nt" else "cordis")
        library = {"darwin": "libcordis_http.dylib", "win32": "cordis_http.dll"}.get(sys.platform, "libcordis_http.so")
        temporary = ROOT / "target/tmp"
        temporary.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=temporary, prefix="web-sources-") as directory:
            case = Path(directory)
            assets = case / "sources/panel/web"
            assets.mkdir(parents=True)
            native = case / "sources/native-http"
            native.mkdir()
            shutil.copyfile(target / "debug" / library, native / library)
            (native / "cordis-plugin.toml").write_text(f'socket="native"\nlibrary="{library}"\nrequires_version="~0.1"\n')
            rejected = case / "sources/stale-store"
            rejected.mkdir()
            kv_library = library.replace("cordis_http", "kv_mem")
            shutil.copyfile(target / "debug" / kv_library, rejected / kv_library)
            (rejected / "cordis-plugin.toml").write_text(f'version="9.9.9"\nsocket="native"\nlibrary="{kv_library}"\n')
            (assets.parent / "cordis-plugin.toml").write_text(
                'name="panel"\nversion="0.1.0"\nsocket="web"\n[web]\nassets="web"\nmount="/panel"\nentry="index.js"\n')
            (case / "cordis.toml").write_text(
                'format_version=2\n[runtime]\nplugin_dir="installed"\nsource_dirs=["sources"]\n'
                'checkpoint_ms=0\nconfirm_ms=0\n[instance.http]\n'
                'plugin="http"\ncomponent="http"\nforwarder=true\n'
                'config={listen="127.0.0.1:0"}\n[instance.panel]\nplugin="panel"\n'
                '[instance.store]\nplugin="kv"\ncomponent="kv-store"\n')
            references = []
            for version in (1, 2):
                (assets / "index.js").write_text(f"export default {version};\n")
                with (case / f"core-{version}.log").open("w+") as log:
                    proc = subprocess.Popen([core, "run"], cwd=case, stdout=log, stderr=log,
                                            creationflags=subprocess.CREATE_NEW_PROCESS_GROUP if os.name == "nt" else 0)
                    try:
                        deadline = time.monotonic() + 15
                        while proc.poll() is None and time.monotonic() < deadline:
                            live = subprocess.run([core, "status"], cwd=case, capture_output=True, timeout=5)
                            if live.returncode == 0:
                                snapshot = json.loads(live.stdout)
                                panel = next((item for item in snapshot["instances"]
                                              if item["name"] == "panel" and item["state"] == "active"), None)
                                if panel:
                                    offline = subprocess.run([core, "status", "--offline"], cwd=case,
                                                             capture_output=True, timeout=5)
                                    if offline.returncode == 0:
                                        source = json.loads(offline.stdout)["instances"].get("panel")
                                        if source:
                                            break
                            time.sleep(0.05)
                        else:
                            log.seek(0)
                            self.fail(f"等待网页来源确认超时或核心退出：{log.read()}")
                        self.assertEqual(source["installed_reference"], panel["reference"])
                        problem = snapshot["instance_errors"]["store"]
                        self.assertIn("stale-store", problem)
                        self.assertIn("9.9.9", problem)
                        self.assertIn("动态库为", problem)
                        saved = Path(source["plugin_directory"]) / panel["reference"] / "web/index.js"
                        self.assertEqual(saved.read_text(), "export default 1;\n")
                        references.append(panel["reference"])
                    finally:
                        if proc.poll() is None:
                            proc.send_signal(signal.CTRL_BREAK_EVENT if os.name == "nt" else signal.SIGTERM)
                            try:
                                proc.wait(timeout=10)
                            except subprocess.TimeoutExpired:
                                proc.kill()
                                proc.wait()
                                raise
                    self.assertEqual(proc.returncode, 0)
            self.assertEqual(references[0], references[1])


if __name__ == "__main__":
    unittest.main()
