import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import time
import tomllib
from urllib.request import urlopen


def run(installation):
    core = installation / "bin" / ("cordis.exe" if os.name == "nt" else "cordis")
    config = tomllib.loads((installation / "cordis.toml").read_text(encoding="utf-8"))
    address = config["instance"]["http"]["config"]["listen"]
    process = subprocess.Popen([core, "run"], cwd=installation,
                               creationflags=subprocess.CREATE_NEW_PROCESS_GROUP if os.name == "nt" else 0)
    try:
        deadline = time.monotonic() + 20
        while process.poll() is None and time.monotonic() < deadline:
            status = subprocess.run([core, "status"], cwd=installation, capture_output=True, timeout=5)
            if status.returncode == 0:
                live = json.loads(status.stdout)
                if live["pid"] == process.pid and any(
                    i["name"] == "http" and i["state"] == "active" for i in live["instances"]
                ):
                    break
            time.sleep(0.1)
        else:
            raise RuntimeError(f"发行包 HTTP 实例启动失败：{process.poll()=}")
        with urlopen(f"http://{address}/", timeout=5) as response:
            if response.status != 200 or b"/_cordis/cordis-web.js" not in response.read():
                raise RuntimeError("HTTP 实例返回的内容与发行包首页不符")
        print(f"GET http://{address}/ 200")
    finally:
        if process.poll() is None:
            process.send_signal(signal.CTRL_BREAK_EVENT if os.name == "nt" else signal.SIGTERM)
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
                raise
    if process.returncode != 0:
        raise RuntimeError(f"发行包停机退出码为 {process.returncode}")


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve())
