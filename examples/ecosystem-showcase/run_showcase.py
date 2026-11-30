#!/usr/bin/env python3
"""E4 跨语言生态标杆 Demo 一键运行与端到端验收脚本（macOS / Windows / Linux 通用）。"""

import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import time
import urllib.request


ROOT = Path(__file__).resolve().parent.parent.parent
HOST_SCRIPT = ROOT / "hosts/cordis-compat-node/src/host.mjs"
PYTHON_SDK = ROOT / "sdks/python"

IS_WIN = sys.platform == "win32"
EXE_SUFFIX = ".exe" if IS_WIN else ""
LIB_PREFIX = "" if IS_WIN else "lib"
LIB_SUFFIX = ".dll" if IS_WIN else (".dylib" if sys.platform == "darwin" else ".so")


def lib_name(stem: str) -> str:
    return f"{LIB_PREFIX}{stem}{LIB_SUFFIX}"


def build_artifacts() -> Path:
    target_dir = ROOT / "target/shared"
    packages = [
        "cordis-runtime",
        "cordis-host",
        "kv-mem",
        "cordis-mcp",
        "cordis-jobs",
        "cordis-storage",
        "cordis-http",
    ]
    cmd = ["cargo", "build", "--target-dir", str(target_dir)]
    for pkg in packages:
        cmd.extend(["-p", pkg])
    subprocess.run(cmd, cwd=ROOT, check=True)
    return target_dir / "debug"


def http_json(url: str, payload: dict) -> dict:
    data = json.dumps(payload).encode("utf-8")
    req = urllib.request.Request(
        url,
        data=data,
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=15) as resp:
        return json.loads(resp.read().decode("utf-8"))


def http_get(url: str) -> tuple[int, str]:
    with urllib.request.urlopen(url, timeout=10) as resp:
        return resp.status, resp.read().decode("utf-8", errors="replace")


def wait_file(path: Path, proc: subprocess.Popen, stderr_path: Path, timeout: float = 30.0) -> None:
    deadline = time.monotonic() + timeout
    while not path.is_file():
        if proc.poll() is not None:
            err = stderr_path.read_text(encoding="utf-8", errors="replace") if stderr_path.is_file() else ""
            raise RuntimeError(f"cordis 提前退出 ({proc.returncode}):\n{err}")
        if time.monotonic() > deadline:
            err = stderr_path.read_text(encoding="utf-8", errors="replace") if stderr_path.is_file() else ""
            raise RuntimeError(f"等待文件超时 {path}:\n{err}")
        time.sleep(0.05)


def main() -> None:
    started = time.monotonic()
    debug_dir = build_artifacts()
    work = ROOT / "target/tmp" / f"ecosystem-showcase-{os.getpid()}-{int(time.time())}"
    if work.exists():
        shutil.rmtree(work)
    (work / "bin").mkdir(parents=True)
    (work / "plugins/py-ai-tool").mkdir(parents=True)
    (work / "plugins/js-compat-tool").mkdir(parents=True)
    (work / "plugins/showcase-ctrl").mkdir(parents=True)

    # 复制核心、宿主与 5 个 Rust 原生插件
    for exe in ("cordis", "cordis-host"):
        shutil.copy2(debug_dir / f"{exe}{EXE_SUFFIX}", work / "bin" / f"{exe}{EXE_SUFFIX}")
    for stem in ("kv_mem", "cordis_mcp", "cordis_jobs", "cordis_storage", "cordis_http"):
        name = lib_name(stem)
        shutil.copy2(debug_dir / name, work / "plugins" / name)

    # 准备 Python kv-py 作为热替换目标（演示 Rust kv-mem -> Python kv-py 不丢状态）
    kv_py_dir = work / "kv-py-v2"
    shutil.copytree(ROOT / "plugins/kv-py", kv_py_dir)
    (kv_py_dir / "launch.py").write_text(
        f"import sys, runpy\nsys.path.insert(0, {json.dumps(str(PYTHON_SDK))})\nrunpy.run_module('kv_py', run_name='__main__')\n",
        encoding="utf-8",
    )
    (kv_py_dir / "cordis-plugin.toml").write_text(
        f'name = "kv"\nversion = "0.1.0"\nsocket = "process"\nprotocol = 1\ncommand = [{json.dumps(sys.executable)}, "-u", "launch.py"]\n',
        encoding="utf-8",
    )

    # 1. Python AI/数据处理插件：注册 MCP 工具 `py_summarize`，带崩溃自愈与 PID 记录
    py_pid_file = work / "py-ai-tool.pid"
    (work / "plugins/py-ai-tool/cordis-plugin.toml").write_text(
        f'name = "py-ai-tool"\nversion = "0.1.0"\nsocket = "process"\nprotocol = 1\ncommand = [{json.dumps(sys.executable)}, "-u", "main.py"]\n'
        "[restart]\nmax = 3\nbackoff_ms = 200\n",
        encoding="utf-8",
    )
    (work / "plugins/py-ai-tool/main.py").write_text(
        f"""import asyncio, json, os, pathlib, sys
sys.path.insert(0, {json.dumps(str(PYTHON_SDK))})
from cordis_sdk import Component, run
import cordis_sdk.wit as wit

PID_FILE = pathlib.Path({json.dumps(str(py_pid_file))})

class SummarizeBinding:
    Tagged = wit.Tagged
    SCHEMA = {{"services": [{{"interface": "cordis.mcp-tool@1.0", "class": "McpTool", "methods": [{{"name": "invoke"}}]}}]}}
    @staticmethod
    async def dispatch(provider, transport, interface, method, args):
        if method == "invoke":
            parsed = json.loads(args[0]) if args and args[0] else {{}}
            jobs = provider["jobs"]
            job_id = await jobs.invoke("cordis.jobs@1.0", "submit", [{{
                "kind": "word-count",
                "payload_json": json.dumps(parsed),
                "max_retries": 0,
            }}])
            async with asyncio.timeout(10):
                while True:
                    job = await jobs.invoke("cordis.jobs@1.0", "status", [job_id])
                    if job is None:
                        raise RuntimeError(f"作业 {{job_id}} 的记录缺失")
                    if job["state"] == "succeeded":
                        result = json.loads(job["result_json"])
                        break
                    if job["state"] not in ("queued", "running"):
                        raise RuntimeError(job["error"] or job["state"])
                    await asyncio.sleep(0.025)
            return {{
                "content_json": json.dumps({{**result, "pid": os.getpid(), "job_id": job_id}}),
                "is_error": False,
            }}
        raise RuntimeError(f"unknown method {{method}}")

async def apply(ctx, config):
    PID_FILE.write_text(str(os.getpid()), encoding="utf-8")
    mcp = await ctx.get("cordis.mcp@1.0", wit)
    jobs = await ctx.get("cordis.jobs@1.0", wit)
    spec = {{
        "name": "py_summarize",
        "description": "Count words and characters with the Rust jobs service",
        "input_schema_json": json.dumps({{"type": "object", "properties": {{"text": {{"type": "string"}}}}, "required": ["text"]}}),
    }}
    tag = ctx.service("cordis.mcp-tool@1.0", {{"jobs": jobs}}, SummarizeBinding)
    reg_id = await mcp.invoke("cordis.mcp@1.0", "register_tool", [spec, tag])
    async def body(scope):
        async def cleanup(_c):
            try:
                await mcp.invoke("cordis.mcp@1.0", "unregister_tool", [reg_id])
            except Exception:
                pass
            mcp.close()
            jobs.close()
        await scope.defer(cleanup)
    await ctx.effect(body, "py-ai-mcp")

run("py-ai-tool", [Component(name="py-ai-tool", inject={{"cordis.mcp@1.0": True, "cordis.jobs@1.0": True}}, apply=apply)], version="0.1.0")
""",
        encoding="utf-8",
    )

    # 2. 原版 JS `import { Service } from "cordis"` 兼容插件
    js_dir = work / "plugins/js-compat-tool"
    (js_dir / "note-service.mjs").write_text(
        """import { Service } from "cordis";
let epoch = 0;
export default class NoteService extends Service {
    static name = "note";
    static inject = ["kv"];
    constructor(ctx) {
        super(ctx, "note", true);
        this.epoch = ++epoch;
    }
    async save(key, text) {
        await this.ctx.kv.put(key, new TextEncoder().encode(text));
        return { epoch: this.epoch, saved: key };
    }
    async load(key) {
        const raw = await this.ctx.kv.get(key);
        return { epoch: this.epoch, text: raw ? new TextDecoder().decode(new Uint8Array(raw)) : null };
    }
}
""",
        encoding="utf-8",
    )
    (js_dir / "compat-plugins.json").write_text(
        json.dumps(
            {
                "name": "js-compat-tool",
                "version": "0.1.0",
                "plugins": [
                    {
                        "name": "js-note",
                        "entry": "./note-service.mjs",
                        "inject": {"kv": {"interface": "kv@1.0", "required": True}},
                        "provides": ["note"],
                        "interfaces": {"kv": "kv@1.0", "note": "compat.note@1.0"},
                    }
                ],
            },
            indent=2,
        ),
        encoding="utf-8",
    )
    node_exe = shutil.which("node") or "node"
    (js_dir / "cordis-plugin.toml").write_text(
        f'name = "js-compat-tool"\nversion = "0.1.0"\nsocket = "process"\nprotocol = 1\n'
        f'command = [{json.dumps(node_exe)}, {json.dumps(str(HOST_SCRIPT))}, "--manifest", "compat-plugins.json"]\n',
        encoding="utf-8",
    )

    # 3. 场景协调器：写入原版 JS 插件状态、执行 Rust kv-mem -> Python kv-py 热替换并验证状态保留
    swap_report = work / "showcase-swap.json"
    (work / "plugins/showcase-ctrl/cordis-plugin.toml").write_text(
        f'name = "showcase-ctrl"\nversion = "0.1.0"\nsocket = "process"\nprotocol = 1\ncommand = [{json.dumps(sys.executable)}, "-u", "main.py"]\n',
        encoding="utf-8",
    )
    (work / "plugins/showcase-ctrl/main.py").write_text(
        f"""import asyncio, json, pathlib, sys
sys.path.insert(0, {json.dumps(str(PYTHON_SDK))})
from cordis_sdk import Component, run
import cordis_sdk.wit as wit

REPORT = pathlib.Path({json.dumps(str(swap_report))})
KV_PY = {json.dumps(str(kv_py_dir))}

async def wait_ticket(manage, tid):
    for _ in range(300):
        out = await manage.invoke("cordis.manage@2.0", "result", [tid])
        if out and out.get("state") != "pending":
            return out
        await asyncio.sleep(0.05)
    raise RuntimeError("ticket timeout")

async def wait_bindings_change(rt, name, old_bindings):
    for _ in range(200):
        snap = await rt.invoke("cordis.runtime@1.3", "snapshot", [])
        for item in snap["instances"]:
            if item["name"] == name and item["state"] == "active" and item.get("bindings") != old_bindings:
                return item
        await asyncio.sleep(0.05)
    raise RuntimeError(f"{{name}} did not rebind")

probe_runs = 0
probe_log = pathlib.Path({json.dumps(str(work / "js-probe.jsonl"))})

async def apply_probe(ctx, config):
    global probe_runs
    probe_runs += 1
    run_no = probe_runs
    async def run_once():
        note = await ctx.get("compat.note@1.0", wit)
        storage = await ctx.get("cordis.storage@1.0", wit)
        try:
            if run_no == 1:
                await storage.invoke("cordis.storage@1.0", "put", ["caller-only", b"isolated-ok"])
                saved = await note.invoke("compat.note@1.0", "save", ["welcome", "hello-from-showcase"])
                data = {{"run": run_no, "saved": saved}}
            else:
                loaded = await note.invoke("compat.note@1.0", "load", ["welcome"])
                iso = await storage.invoke("cordis.storage@1.0", "get", ["caller-only"])
                data = {{"run": run_no, "loaded": loaded, "storage": bytes(iso).decode() if iso else None}}
            with probe_log.open("a", encoding="utf-8") as f:
                f.write(json.dumps(data) + "\\n")
        finally:
            note.close()
            storage.close()
    await ctx.task(run_once, f"showcase-probe-{{run_no}}")

async def run_ctrl(ctx):
    rt = await ctx.get("cordis.runtime@1.3", wit)
    manage = await ctx.get("cordis.manage@2.0", wit)
    out = {{}}
    try:
        # 等待 probe 第 1 轮写入完成
        for _ in range(200):
            if probe_log.is_file() and len(probe_log.read_text().splitlines()) >= 1:
                break
            await asyncio.sleep(0.05)
        snap0 = await rt.invoke("cordis.runtime@1.3", "snapshot", [])
        old_bindings = next(i["bindings"] for i in snap0["instances"] if i["name"] == "js-note")
        ref = await manage.invoke("cordis.manage@2.0", "install", [KV_PY])
        ticket = await manage.invoke("cordis.manage@2.0", "replace", ["kv", ref])
        out["swap"] = await wait_ticket(manage, ticket["id"])
        await wait_bindings_change(rt, "js-note", old_bindings)
        for _ in range(200):
            lines = probe_log.read_text().splitlines() if probe_log.is_file() else []
            if len(lines) >= 2:
                out["probes"] = [json.loads(x) for x in lines]
                break
            await asyncio.sleep(0.05)
        out["ok"] = True
    except Exception as err:
        out["ok"] = False
        out["error"] = repr(err)
    finally:
        rt.close()
        manage.close()
        tmp = REPORT.with_suffix(".tmp")
        tmp.write_text(json.dumps(out, ensure_ascii=False, indent=2), encoding="utf-8")
        tmp.replace(REPORT)

async def apply_ctrl(ctx, config):
    await ctx.task(lambda: run_ctrl(ctx), "showcase-ctrl")

run("showcase-ctrl", [
    Component(name="probe", inject={{"compat.note@1.0": True, "cordis.storage@1.0": True}}, apply=apply_probe),
    Component(name="ctrl", inject={{"cordis.runtime@1.3": True, "cordis.manage@2.0": True}}, apply=apply_ctrl),
], version="0.1.0")
""",
        encoding="utf-8",
    )

    mcp_listen_file = work / "mcp-listen.txt"
    (work / "cordis.toml").write_text(
        f"""format_version = 2
requires_core = ">=0.1.10,<0.2.0"

[runtime]
plugin_dir = ".cordis/plugins"
source_dirs = ["plugins"]
invoke_timeout_ms = 30000

[instance.kv]
plugin = {json.dumps(lib_name("kv_mem"))}
component = "kv-store"
group = "kv"

[instance.storage]
plugin = {json.dumps(lib_name("cordis_storage"))}
component = "storage"

[instance.jobs]
plugin = {json.dumps(lib_name("cordis_jobs"))}
component = "jobs"

[instance.http]
plugin = {json.dumps(lib_name("cordis_http"))}
component = "http"
forwarder = true
config = {{ listen = "127.0.0.1:0" }}

[instance.mcp]
plugin = {json.dumps(lib_name("cordis_mcp"))}
component = "mcp-server"
config = {{ listen = "127.0.0.1:0", listen_file = {json.dumps(str(mcp_listen_file))} }}

[instance.rust-math]
plugin = {json.dumps(lib_name("cordis_mcp"))}
component = "rust-math-tool"

[instance.py-ai-tool]
plugin = "py-ai-tool"
component = "py-ai-tool"

[instance.js-note]
plugin = "js-compat-tool"
component = "js-note"

[instance.probe]
plugin = "showcase-ctrl"
component = "probe"

[instance.ctrl]
plugin = "showcase-ctrl"
component = "ctrl"
grants = {{ "cordis.manage@2" = ["install", "replace"] }}
""",
        encoding="utf-8",
    )

    stdout_path = work / "core.stdout.log"
    stderr_path = work / "core.stderr.log"
    core_bin = work / "bin" / f"cordis{EXE_SUFFIX}"
    proc = subprocess.Popen(
        [str(core_bin), "run"],
        cwd=work,
        stdin=subprocess.DEVNULL,
        stdout=stdout_path.open("w", encoding="utf-8"),
        stderr=stderr_path.open("w", encoding="utf-8"),
    )

    try:
        # 1. 等待 MCP 服务与热替换报告就绪
        wait_file(mcp_listen_file, proc, stderr_path, timeout=30.0)
        mcp_addr = mcp_listen_file.read_text(encoding="utf-8").strip()
        mcp_url = f"http://{mcp_addr}/mcp"

        # 等待 Rust + Python 两个 MCP 工具到位
        deadline = time.monotonic() + 25.0
        tool_names = set()
        while time.monotonic() < deadline:
            resp = http_json(mcp_url, {"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}})
            tool_names = {t["name"] for t in resp["result"]["tools"]}
            if {"rust_sum", "py_summarize"}.issubset(tool_names):
                break
            time.sleep(0.05)
        assert {"rust_sum", "py_summarize"}.issubset(tool_names), f"MCP 工具不完整: {tool_names}"

        # 2. 调用 Rust 与 Python MCP 工具
        r_sum = http_json(mcp_url, {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "rust_sum", "arguments": {"a": 100, "b": 23}}})
        sum_data = json.loads(r_sum["result"]["content"][0]["text"])
        assert sum_data["sum"] == 123

        r_py1 = http_json(mcp_url, {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "py_summarize", "arguments": {"text": "rust cordis public ecosystem"}}})
        py1_data = json.loads(r_py1["result"]["content"][0]["text"])
        assert py1_data["words"] == 4
        pid_before = int(py1_data["pid"])

        # 3. 确认热替换（Rust kv-mem -> Python kv-py）后原版 JS 插件自动重绑并无损读回状态
        wait_file(swap_report, proc, stderr_path, timeout=30.0)
        swap_data = json.loads(swap_report.read_text(encoding="utf-8"))
        assert swap_data["ok"] is True, f"热替换场景失败: {swap_data}"
        assert swap_data["swap"]["state"] == "succeeded"
        assert swap_data["probes"][1]["loaded"]["epoch"] == 2
        assert swap_data["probes"][1]["loaded"]["text"] == "hello-from-showcase"
        assert swap_data["probes"][1]["storage"] == "isolated-ok"

        # 4. 进程崩溃自愈：强制杀死 Python AI 工具进程，验证核心自动重启并恢复 MCP 工具
        if IS_WIN:
            subprocess.run(["taskkill", "/F", "/PID", str(pid_before)], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        else:
            os.kill(pid_before, signal.SIGKILL)

        healed_pid = None
        heal_deadline = time.monotonic() + 20.0
        while time.monotonic() < heal_deadline:
            try:
                r_py2 = http_json(mcp_url, {"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "py_summarize", "arguments": {"text": "self healed ok"}}})
                if not r_py2["result"].get("isError"):
                    py2_data = json.loads(r_py2["result"]["content"][0]["text"])
                    if int(py2_data["pid"]) != pid_before and py2_data["words"] == 3:
                        healed_pid = int(py2_data["pid"])
                        break
            except Exception:
                pass
            time.sleep(0.1)
        assert healed_pid is not None, f"Python 进程崩溃后未自愈恢复（原 PID={pid_before}）"

        # 从 HTTP 插件自己的监听地址读取它提供的页面。
        http_listener = work / "state/data/http/listeners/http.json"
        wait_file(http_listener, proc, stderr_path, timeout=10)
        http_addr = json.loads(http_listener.read_text(encoding="utf-8"))["bound"]
        http_status, page = http_get(f"http://{http_addr}/")
        assert http_status == 200 and "/_cordis/cordis-web.js" in page

        elapsed = round(time.monotonic() - started, 2)
        print(
            "ECOSYSTEM_SHOWCASE_OK",
            json.dumps(
                {
                    "elapsed_seconds": elapsed,
                    "rust_sum": sum_data,
                    "py_pid_before": pid_before,
                    "py_pid_healed": healed_pid,
                    "js_compat_after_kv_swap": swap_data["probes"][1]["loaded"],
                    "storage_isolated": swap_data["probes"][1]["storage"],
                    "http_page_status": http_status,
                },
                ensure_ascii=False,
            ),
        )
    finally:
        if proc.poll() is None:
            if IS_WIN:
                proc.terminate()
            else:
                proc.send_signal(signal.SIGTERM)
            try:
                proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
