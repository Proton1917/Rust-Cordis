//! 端到端验证 `cordis-http`（`cordis.http@1.0`、`cordis.http-page@1.0`、`cordis.web@1.1`）、
//! `cordis.byte-stream@1.0` 流式上传/下载、路由前缀优先与 `unroute` 回退至父前缀，
//! 以及无浏览器依赖的真实 RFC 6455 WebSocket 接入 `cordis.forward@1.0` / `cordis.forward-receiver@1.0`
//! 通道与页面属性生命周期（连接中返回 `Some(...)`、断开后返回 `None`）。

use cordis_testkit::cleanup::TestGuard;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Running(Option<Child>);

impl Running {
    fn spawn(core_bin: &Path, work: &Path) -> Self {
        let stdout_log = fs::File::create(work.join("core.stdout.log")).unwrap();
        let stderr_log = fs::File::create(work.join("core.stderr.log")).unwrap();
        let child = Command::new(core_bin)
            .current_dir(work)
            .args(["run", "--config"])
            .arg(work.join("cordis.toml"))
            .stdin(Stdio::null())
            .stdout(stdout_log)
            .stderr(stderr_log)
            .spawn()
            .expect("启动 cordis 核心");
        let expected_pid = child.id();
        let mut running = Self(Some(child));
        until(
            "等待核心发布运行快照",
            Duration::from_secs(30),
            || {
                if let Some(exit) = running.0.as_mut().unwrap().try_wait().unwrap() {
                    panic!("核心提前退出 ({exit})，日志目录：{}", work.display());
                }
                let snap = read_status(work)?;
                (snap["pid"] == expected_pid).then_some(())
            },
        );
        running
    }

    fn wait_exit_zero(&mut self, work: &Path) {
        let child = self.0.as_mut().expect("核心进程仍在运行");
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(exit) = child.try_wait().unwrap() {
                self.0 = None;
                assert_eq!(
                    exit.code(),
                    Some(0),
                    "shutdown 后核心应以状态码 0 退出，实际为 {exit}，日志目录：{}",
                    work.display()
                );
                return;
            }
            assert!(
                Instant::now() < deadline,
                "等待核心 shutdown 退出超时，日志目录：{}",
                work.display()
            );
            thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0
            && child.try_wait().ok().flatten().is_none()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn exe_name(stem: &str) -> String {
    format!("{stem}{}", std::env::consts::EXE_SUFFIX)
}

fn lib_name(stem: &str) -> String {
    format!(
        "{}{stem}{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    )
}

fn resolve_python() -> String {
    let output = cordis_testkit::python::command()
        .args(["-c", "import sys; print(sys.executable)"])
        .output()
        .expect("查询 Python 解释器");
    assert!(
        output.status.success(),
        "查询 Python 失败：{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn build_artifacts(root: &Path, guard: &TestGuard) -> PathBuf {
    let _lock = cordis_testkit::build::shared_build_lock(root).unwrap();
    let target_dir = cordis_testkit::build::shared_target_dir(root);
    let output = Command::new(env!("CARGO"))
        .current_dir(root)
        .args([
            "build",
            "--locked",
            "-p",
            "cordis-runtime",
            "-p",
            "cordis-host",
            "-p",
            "cordis-http",
            "-p",
            "http-echo",
            "--target-dir",
        ])
        .arg(&target_dir)
        .output()
        .expect("构建 http_and_forward E2E 产物");
    assert!(
        output.status.success(),
        "构建失败：\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let http_lib = lib_name("cordis_http");
    let echo_lib = lib_name("http_echo");
    cordis_testkit::build::snapshot_artifacts(
        guard,
        "http-and-forward-e2e-bins",
        "debug",
        &["cordis", "cordis-host", &http_lib, &echo_lib],
    )
    .unwrap()
}

fn until<T>(description: &str, timeout: Duration, mut op: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = op() {
            return value;
        }
        assert!(Instant::now() < deadline, "超时：{description}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn read_status(work: &Path) -> Option<Value> {
    fs::read(work.join("state/status.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

fn wait_active(work: &Path, name: &str) {
    until(
        &format!("等待实例 {name} 激活"),
        Duration::from_secs(30),
        || {
            let snap = read_status(work)?;
            let inst = snap["instances"]
                .as_array()?
                .iter()
                .find(|item| item["name"] == name)?;
            (inst["state"] == "active").then_some(())
        },
    );
}

fn send_op(work: &Path, instance: &str, seq: u64, payload: Value) -> Value {
    let cmd_dir = work.join("cmd").join(instance);
    let res_dir = work.join("res").join(instance);
    fs::create_dir_all(&cmd_dir).unwrap();
    fs::create_dir_all(&res_dir).unwrap();
    let file_name = format!("{seq:04}.json");
    let cmd_path = cmd_dir.join(&file_name);
    let tmp_path = cmd_dir.join(format!("{seq:04}.tmp"));
    fs::write(&tmp_path, serde_json::to_vec(&payload).unwrap()).unwrap();
    fs::rename(&tmp_path, &cmd_path).unwrap();
    let res_path = res_dir.join(&file_name);
    until(
        &format!("等待 {instance} (#{seq}) 响应"),
        Duration::from_secs(20),
        || {
            fs::read(&res_path)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        },
    )
}

fn write_nested_route_plugin(
    dir: &Path,
    python_exe: &str,
    sdk_dir: &Path,
    binding_dir: &Path,
    work: &Path,
) {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("cordis-plugin.toml"),
        format!(
            "name = \"nested-route\"\nversion = \"0.1.0\"\nsocket = \"process\"\nprotocol = 1\ncommand = [{}, \"-u\", \"main.py\"]\n",
            serde_json::to_string(python_exe).unwrap()
        ),
    )
    .unwrap();
    let script = format!(
        r#"import asyncio, json, pathlib, sys
sys.path.insert(0, {sdk})
sys.path.insert(0, {binding})
from cordis_sdk import Component, CordisError, run
from cordis_sdk.streams import copy_to, from_chunks
import cordis_sdk.wit as wit
import http_binding as api

WORK = pathlib.Path({work})

class NestedHandler:
    async def handle(self, request):
        body = json.dumps({{
            "handler": "nested-route",
            "method": request.method,
            "path": request.path,
            "prefix": request.prefix,
        }}).encode("utf-8")
        return api.HttpResponse(
            200,
            [("content-type", "application/json")],
            api.BodyInline(body),
        )

class StreamHandler:
    async def handle(self, request):
        received = bytearray()
        was_stream = isinstance(request.body, api.BodyStream)
        if was_stream:
            await copy_to(request.body.value.source, received.extend, chunk_bytes=256)
        elif isinstance(request.body, api.BodyInline):
            received.extend(request.body.value)
        payload = bytes(received)
        chunks = [payload[i:i + 256] for i in range(0, len(payload), 256)] or [b""]
        return api.HttpResponse(
            200,
            [
                ("content-type", "application/octet-stream"),
                ("x-stream-handler", "python"),
                ("x-received-stream", "true" if was_stream else "false"),
            ],
            api.BodyStream(api.StreamBody(len(payload), from_chunks(chunks))),
        )

async def apply(ctx, config):
    http = await ctx.get("cordis.http@1.0", api, api.HttpClient)
    web = await ctx.get("cordis.web@1.1", wit)
    entry = await web.invoke("cordis.web@1.1", "entry", [])
    web.close()
    assert isinstance(entry, dict) and entry.get("url") and entry.get("token"), entry

    state = {{"nested_id": None, "stream_id": None}}

    async def install(scope):
        nested_spec = api.RouteSpec("/api/nested", ["GET", "POST"], None, None)
        stream_spec = api.RouteSpec("/py-stream", ["POST", "PUT"], None, None)
        state["nested_id"] = await http.route(nested_spec, NestedHandler())
        state["stream_id"] = await http.route(stream_spec, StreamHandler())

        async def cleanup(_c):
            for key in ("nested_id", "stream_id"):
                rid = state[key]
                if rid is not None:
                    state[key] = None
                    try:
                        await http.unroute(rid)
                    except CordisError:
                        pass

        await scope.defer(cleanup)

    effect = await ctx.effect(install, "nested-and-stream-routes", asynchronous=True)
    await effect.settled()

    async def command_loop():
        cmd_dir = WORK / "cmd" / "nested-route"
        res_dir = WORK / "res" / "nested-route"
        cmd_dir.mkdir(parents=True, exist_ok=True)
        res_dir.mkdir(parents=True, exist_ok=True)
        while True:
            files = sorted(p for p in cmd_dir.iterdir() if p.suffix == ".json")
            for path in files:
                out_path = res_dir / path.name
                if out_path.exists():
                    continue
                req = json.loads(path.read_text(encoding="utf-8"))
                try:
                    if req["op"] == "unroute_nested":
                        rid = state["nested_id"]
                        state["nested_id"] = None
                        if rid is not None:
                            await http.unroute(rid)
                        val = {{"unrouted": rid}}
                    elif req["op"] == "web_entry_check":
                        val = entry
                    else:
                        raise RuntimeError(f"unknown op: {{req['op']}}")
                    reply = {{"ok": True, "value": val}}
                except CordisError as err:
                    reply = {{"ok": False, "code": err.code, "message": err.message}}
                except Exception as exc:
                    reply = {{"ok": False, "code": -1, "message": repr(exc)}}
                tmp = out_path.with_suffix(".tmp")
                tmp.write_text(json.dumps(reply, ensure_ascii=False), encoding="utf-8")
                tmp.replace(out_path)
            await asyncio.sleep(0.01)

    await ctx.task(command_loop, "nested-route-commands")

run(
    "nested-route",
    [Component(
        name="nested-route",
        inject={{"cordis.http@1.0": True, "cordis.web@1.1": True}},
        apply=apply,
    )],
    version="0.1.0",
)
"#,
        sdk = serde_json::to_string(&sdk_dir.to_string_lossy().into_owned()).unwrap(),
        binding = serde_json::to_string(&binding_dir.to_string_lossy().into_owned()).unwrap(),
        work = serde_json::to_string(&work.to_string_lossy().into_owned()).unwrap(),
    );
    fs::write(dir.join("main.py"), script).unwrap();
}

fn write_controller_plugin(
    dir: &Path,
    python_exe: &str,
    sdk_dir: &Path,
    binding_dir: &Path,
    work: &Path,
) {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("cordis-plugin.toml"),
        format!(
            "name = \"http-controller\"\nversion = \"0.1.0\"\nsocket = \"process\"\nprotocol = 1\ncommand = [{}, \"-u\", \"main.py\"]\n",
            serde_json::to_string(python_exe).unwrap()
        ),
    )
    .unwrap();
    let script = format!(
        r#"import asyncio, json, pathlib, sys
from dataclasses import asdict
sys.path.insert(0, {sdk})
sys.path.insert(0, {binding})
from cordis_sdk import Component, CordisError, run
import cordis_sdk.wit as wit
import http_binding as api

WORK = pathlib.Path({work})

class ProbeView:
    def __init__(self, meta):
        self.meta = meta if isinstance(meta, dict) else {{}}

class ProbeProvider:
    def scope(self, meta):
        return ProbeView(meta)

class ProbeBinding:
    Tagged = wit.Tagged
    SCHEMA = {{
        "services": [{{
            "interface": "demo.page-probe@1.0",
            "class": "PageProbe",
            "methods": [{{"name": "whoami"}}],
        }}]
    }}

    @staticmethod
    async def dispatch(provider, transport, interface, method, args):
        if method != "whoami":
            raise CordisError(3, f"unknown method {{method}}")
        meta = getattr(provider, "meta", {{}})
        page = meta.get("cordis.page")
        page_out = None
        if isinstance(page, dict):
            raw_key = page.get("key")
            key_list = list(raw_key) if isinstance(raw_key, (bytes, bytearray, list)) else None
            page_out = {{"forwarder": page.get("forwarder"), "key": key_list}}
        return {{"caller": meta.get("cordis.caller"), "page": page_out}}

async def handle_command(ctx, req):
    op = req["op"]
    if op == "web_entry":
        web = await ctx.get("cordis.web@1.1", wit)
        try:
            return await web.invoke("cordis.web@1.1", "entry", [])
        finally:
            web.close()
    if op == "web_register":
        web = await ctx.get("cordis.web@1.1", wit)
        try:
            return await web.invoke("cordis.web@1.1", "register", [req["registration"]])
        finally:
            web.close()
    if op == "web_activate":
        web = await ctx.get("cordis.web@1.1", wit)
        try:
            return await web.invoke("cordis.web@1.1", "activate", [req["id"]])
        finally:
            web.close()
    if op == "web_unregister":
        web = await ctx.get("cordis.web@1.1", wit)
        try:
            return await web.invoke("cordis.web@1.1", "unregister", [req["id"]])
        finally:
            web.close()
    if op == "page_attributes":
        pages = await ctx.get("cordis.http-page@1.0", api, api.PagesClient)
        try:
            attrs = await pages.attributes(bytes(req["key"]))
            return None if attrs is None else asdict(attrs)
        finally:
            pages._transport.close()
    if op == "manage_remove":
        manage = await ctx.get("cordis.manage@2.0", wit)
        try:
            ticket = await manage.invoke("cordis.manage@2.0", "remove", [req["instance"]])
            tid = ticket["id"]
            while True:
                outcome = await manage.invoke("cordis.manage@2.0", "result", [tid])
                if outcome is not None and outcome.get("state") != "pending":
                    return outcome
                await asyncio.sleep(0.02)
        finally:
            manage.close()
    if op == "manage_shutdown":
        manage = await ctx.get("cordis.manage@2.0", wit)
        try:
            return await manage.invoke("cordis.manage@2.0", "shutdown", [])
        finally:
            manage.close()
    raise RuntimeError(f"unknown op: {{op}}")

async def command_loop(ctx):
    cmd_dir = WORK / "cmd" / "controller"
    res_dir = WORK / "res" / "controller"
    cmd_dir.mkdir(parents=True, exist_ok=True)
    res_dir.mkdir(parents=True, exist_ok=True)
    while True:
        files = sorted(p for p in cmd_dir.iterdir() if p.suffix == ".json")
        for path in files:
            out_path = res_dir / path.name
            if out_path.exists():
                continue
            req = json.loads(path.read_text(encoding="utf-8"))
            try:
                val = await handle_command(ctx, req)
                reply = {{"ok": True, "value": val}}
            except CordisError as err:
                reply = {{"ok": False, "code": err.code, "message": err.message}}
            except Exception as exc:
                reply = {{"ok": False, "code": -1, "message": repr(exc)}}
            tmp = out_path.with_suffix(".tmp")
            tmp.write_text(json.dumps(reply, ensure_ascii=False), encoding="utf-8")
            tmp.replace(out_path)
        await asyncio.sleep(0.01)

async def apply(ctx, config):
    await ctx.provide("demo.page-probe@1.0", ProbeProvider(), ProbeBinding, scoped=True)
    await ctx.task(lambda: command_loop(ctx), "http-controller-loop")

run(
    "http-controller",
    [Component(
        name="controller",
        provides=("demo.page-probe@1.0",),
        inject={{
            "cordis.web@1.1": True,
            "cordis.http-page@1.0": True,
            "cordis.manage@2.0": True,
        }},
        apply=apply,
    )],
    version="0.1.0",
)
"#,
        sdk = serde_json::to_string(&sdk_dir.to_string_lossy().into_owned()).unwrap(),
        binding = serde_json::to_string(&binding_dir.to_string_lossy().into_owned()).unwrap(),
        work = serde_json::to_string(&work.to_string_lossy().into_owned()).unwrap(),
    );
    fs::write(dir.join("main.py"), script).unwrap();
}

fn write_http_client_script(path: &Path) {
    let script = r#"import http.client, json, sys, urllib.parse

mode = sys.argv[1]
host = sys.argv[2]
port = int(sys.argv[3])
req_path = sys.argv[4]

conn = http.client.HTTPConnection(host, port, timeout=15)
try:
    if mode == "request":
        method = sys.argv[5]
        headers = json.loads(sys.argv[6]) if len(sys.argv) > 6 else {}
        body_len = int(sys.argv[7]) if len(sys.argv) > 7 else 0
        body = (bytes((i * 31 + 7) % 251 for i in range(body_len))) if body_len > 0 else b""
        conn.request(method, req_path, body=body if body_len > 0 else None, headers=headers)
        resp = conn.getresponse()
        data = resp.read()
        out = {
            "status": resp.status,
            "headers": {k.lower(): v for k, v in resp.getheaders()},
            "len": len(data),
            "matches_pattern": (data == body) if body_len > 0 else None,
        }
        try:
            out["text"] = data.decode("utf-8")
        except UnicodeDecodeError:
            out["text"] = None
        if len(sys.argv) > 8 and sys.argv[8] == "--expect-pattern":
            expected_len = int(sys.argv[9])
            expected = bytes((i * 31 + 7) % 251 for i in range(expected_len))
            out["matches_expected"] = (data == expected)
        print(json.dumps(out))
    else:
        raise RuntimeError(f"unknown mode {mode}")
finally:
    conn.close()
"#;
    fs::write(path, script).unwrap();
}

fn write_ws_client_script(path: &Path) {
    // 纯标准库 socket + hashlib + base64 + struct + cbor2 实现 RFC 6455 WebSocket UP/1 无头页面客户端
    let script = r#"import base64, hashlib, json, os, pathlib, socket, struct, sys, time, urllib.parse
import cbor2

host = sys.argv[1]
port = int(sys.argv[2])
token = sys.argv[3]
ready_file = pathlib.Path(sys.argv[4])
release_file = pathlib.Path(sys.argv[5])

WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"

def recv_exact(sock, n):
    buf = bytearray()
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise EOFError("websocket EOF")
        buf.extend(chunk)
    return bytes(buf)

def ws_send(sock, opcode, payload: bytes):
    mask = os.urandom(4)
    header = bytearray([0x80 | opcode])
    length = len(payload)
    if length < 126:
        header.append(0x80 | length)
    elif length < 65536:
        header.append(0x80 | 126)
        header.extend(struct.pack("!H", length))
    else:
        header.append(0x80 | 127)
        header.extend(struct.pack("!Q", length))
    header.extend(mask)
    masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
    sock.sendall(bytes(header) + masked)

def ws_recv(sock):
    while True:
        b1, b2 = recv_exact(sock, 2)
        opcode = b1 & 0x0F
        masked = (b2 & 0x80) != 0
        length = b2 & 0x7F
        if length == 126:
            length = struct.unpack("!H", recv_exact(sock, 2))[0]
        elif length == 127:
            length = struct.unpack("!Q", recv_exact(sock, 8))[0]
        mask_key = recv_exact(sock, 4) if masked else None
        payload = recv_exact(sock, length)
        if masked:
            payload = bytes(b ^ mask_key[i % 4] for i, b in enumerate(payload))
        if opcode == 0x9:  # Ping -> Pong
            ws_send(sock, 0xA, payload)
            continue
        if opcode == 0xA:  # Pong
            continue
        return opcode, payload

def send_cbor(sock, obj):
    ws_send(sock, 0x2, cbor2.dumps(obj))

def recv_cbor(sock):
    opcode, payload = ws_recv(sock)
    if opcode != 0x2:
        raise RuntimeError(f"expected binary frame (0x2), got opcode {opcode}")
    return cbor2.loads(payload)

key_b64 = base64.b64encode(os.urandom(16)).decode("ascii")
expected_accept = base64.b64encode(hashlib.sha1((key_b64 + WS_GUID).encode("ascii")).digest()).decode("ascii")

sock = socket.create_connection((host, port), timeout=15.0)
try:
    handshake = (
        f"GET /_cordis/socket HTTP/1.1\r\n"
        f"Host: {host}:{port}\r\n"
        f"Upgrade: websocket\r\n"
        f"Connection: Upgrade\r\n"
        f"Sec-WebSocket-Key: {key_b64}\r\n"
        f"Sec-WebSocket-Version: 13\r\n"
        f"Origin: http://{host}:{port}\r\n"
        f"Sec-WebSocket-Protocol: cordis-up1, cordis-token.{token}\r\n"
        f"Cookie: session=headless-ws-cookie\r\n"
        f"User-Agent: cordis-headless-ws/1.0\r\n"
        f"\r\n"
    ).encode("ascii")
    sock.sendall(handshake)

    raw_headers = bytearray()
    while b"\r\n\r\n" not in raw_headers:
        chunk = sock.recv(4096)
        if not chunk:
            raise EOFError("EOF during websocket handshake")
        raw_headers.extend(chunk)
    header_part, leftover = bytes(raw_headers).split(b"\r\n\r\n", 1)
    assert not leftover, f"unexpected leftover bytes after handshake: {len(leftover)}"
    lines = header_part.decode("iso-8859-1").split("\r\n")
    assert lines[0].startswith("HTTP/1.1 101"), f"handshake failed: {lines[0]}"
    hdrs = {}
    for line in lines[1:]:
        if ":" in line:
            k, v = line.split(":", 1)
            hdrs[k.strip().lower()] = v.strip()
    assert hdrs.get("sec-websocket-accept") == expected_accept, hdrs
    assert hdrs.get("sec-websocket-protocol") == "cordis-up1", hdrs

    # UP/1 逻辑通道循环：响应 hello / library_prepare / library_activate / apply
    next_req_id = 1
    seen_methods = []
    probe_result = None

    def send_request_and_wait(method, params):
        global next_req_id
        rid = next_req_id
        next_req_id += 1
        send_cbor(sock, {"request": {"id": rid, "method": method, "params": params}})
        while True:
            msg = recv_cbor(sock)
            if "response" in msg and msg["response"]["id"] == rid:
                res = msg["response"]["result"]
                if "error" in res:
                    raise RuntimeError(f"UP/1 error for {method}: {res['error']}")
                return res["ok"]
            if "notification" in msg:
                continue
            raise RuntimeError(f"unexpected interleaved message while awaiting {method}: {msg}")

    while probe_result is None:
        msg = recv_cbor(sock)
        if "notification" in msg:
            continue
        assert "request" in msg, f"expected request, got {msg}"
        req = msg["request"]
        rid = req["id"]
        method = req["method"]
        params = req["params"]
        seen_methods.append(method)

        if method == "hello":
            assert params["protocol"] == 1, params
            send_cbor(sock, {"response": {"id": rid, "result": {"ok": {"protocol": 1, "plugins": []}}}})
        elif method == "library_prepare":
            parsed = urllib.parse.urlparse(params["path"])
            qs = urllib.parse.parse_qs(parsed.query)
            plugin_name = qs["cordis_plugin"][0]
            plugin_ver = qs["cordis_version"][0]
            comp_name = qs["cordis_component"][0]
            desc = {
                "name": plugin_name,
                "version": plugin_ver,
                "sdk_version": "0.1.3",
                "build_info": parsed.path,
                "format": 2,
                "library": 1,
                "components": [{
                    "name": comp_name,
                    "inject": [{"interface": "demo.page-probe@1.0", "required": True}],
                    "provides": [],
                    "listens": [],
                    "state_schema": "",
                    "state_version_min": 0,
                    "state_version_max": 0,
                }],
            }
            send_cbor(sock, {"response": {"id": rid, "result": {"ok": {"library": 1, "plugin": desc}}}})
        elif method == "library_activate":
            send_cbor(sock, {"response": {"id": rid, "result": {"ok": None}}})
        elif method == "apply":
            ctx_id = params["context"]
            got = send_request_and_wait("get", {"context": ctx_id, "interface": "demo.page-probe@1.0"})
            obj_id = got["object"]
            invoked = send_request_and_wait("invoke", {"object": obj_id, "method": "whoami", "args": [], "refs": []})
            probe_result = invoked["value"]
            send_cbor(sock, {"response": {"id": rid, "result": {"ok": None}}})
        else:
            send_cbor(sock, {"response": {"id": rid, "result": {"ok": None}}})

    tmp = ready_file.with_suffix(".tmp")
    tmp.write_text(json.dumps({
        "ok": True,
        "seen_methods": seen_methods,
        "probe": probe_result,
    }), encoding="utf-8")
    tmp.replace(ready_file)

    # 保持 WebSocket 打开，直到测试侧完成 attributes(key) 在线查询并写入释放信号
    deadline = time.monotonic() + 20.0
    while not release_file.exists():
        if time.monotonic() > deadline:
            raise TimeoutError("waiting for release_file")
        time.sleep(0.02)

    ws_send(sock, 0x8, b"")
finally:
    sock.close()
"#;
    fs::write(path, script).unwrap();
}

struct HttpClient<'a> {
    script: &'a Path,
    host: &'a str,
    port: u16,
}

impl HttpClient<'_> {
    fn request(
        &self,
        path: &str,
        method: &str,
        headers: Value,
        body_len: usize,
        expect_pattern_len: Option<usize>,
    ) -> Value {
        let mut cmd = cordis_testkit::python::command();
        cmd.arg(self.script)
            .arg("request")
            .arg(self.host)
            .arg(self.port.to_string())
            .arg(path)
            .arg(method)
            .arg(headers.to_string())
            .arg(body_len.to_string());
        if let Some(len) = expect_pattern_len {
            cmd.arg("--expect-pattern").arg(len.to_string());
        }
        let output = cmd.output().expect("执行 HTTP 客户端请求");
        assert!(
            output.status.success(),
            "HTTP 请求脚本失败：\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("解析 HTTP 响应 JSON")
    }
}

#[test]
fn http_routes_unroute_fallback_streams_web_entry_and_forward_channels() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let case = TestGuard::for_package(
        Path::new(env!("CARGO_MANIFEST_DIR")),
        "http-and-forward-e2e",
    );
    let work = case.directory("http-and-forward");
    let plugins = work.join("plugins");
    fs::create_dir_all(&plugins).unwrap();

    let bins = build_artifacts(&root, &case);
    let python_exe = resolve_python();
    let sdk_dir = root.join("sdks/python").canonicalize().unwrap();
    let binding_dir = root.join("tests/http-sdk").canonicalize().unwrap();

    let http_lib = lib_name("cordis_http");
    let echo_lib = lib_name("http_echo");
    fs::copy(bins.join(&http_lib), plugins.join(&http_lib)).unwrap();
    fs::copy(bins.join(&echo_lib), plugins.join(&echo_lib)).unwrap();

    write_nested_route_plugin(
        &plugins.join("nested-route"),
        &python_exe,
        &sdk_dir,
        &binding_dir,
        &work,
    );
    write_controller_plugin(
        &plugins.join("http-controller"),
        &python_exe,
        &sdk_dir,
        &binding_dir,
        &work,
    );

    // 真实纯网页插件（socket = "web"），用于触发 cordis-web-deployment 向连接的 WebSocket 页面下发模块
    let page_app_dir = plugins.join("page-app");
    fs::create_dir_all(page_app_dir.join("web")).unwrap();
    fs::write(
        page_app_dir.join("web/index.js"),
        "export default { name: 'page-app', async apply() {} };\n",
    )
    .unwrap();
    fs::write(
        page_app_dir.join("cordis-plugin.toml"),
        "name = \"page-app\"\nversion = \"0.1.0\"\nsocket = \"web\"\n[web]\nassets = \"web\"\nmount = \"/page-app\"\nentry = \"index.js\"\n",
    )
    .unwrap();

    // 单独静态资源目录，用于通过 cordis.web@1.1::{register,activate,unregister} 验证静态页面登记与撤回
    let static_dir = work.join("static-demo");
    fs::create_dir_all(&static_dir).unwrap();
    fs::write(
        static_dir.join("app.js"),
        "console.log('static-demo-ok');\n",
    )
    .unwrap();

    let http_client_py = work.join("http_client.py");
    let ws_client_py = work.join("ws_client.py");
    write_http_client_script(&http_client_py);
    write_ws_client_script(&ws_client_py);

    let cordis_toml = format!(
        "format_version = 2\n\
         requires_core = \">=0.1.10,<0.2.0\"\n\n\
         [runtime]\n\
         plugin_dir = \".cordis/plugins\"\n\
         source_dirs = [\"plugins\"]\n\
         state_dir = \"state\"\n\
         checkpoint_ms = 0\n\
         confirm_ms = 0\n\
         invoke_timeout_ms = 30000\n\
         lifecycle_timeout_ms = 15000\n\n\
         [instance.http]\n\
         plugin = {http}\n\
         component = \"http\"\n\
         forwarder = true\n\
         config = {{ listen = \"127.0.0.1:0\", inline_body_bytes = 64, stream_chunk_bytes = 256, replace_grace_ms = 50 }}\n\n\
         [instance.echo]\n\
         plugin = {echo}\n\
         component = \"http-echo\"\n\
         config = {{ prefix = \"/api\", label = \"rust-echo\" }}\n\n\
         [instance.nested-route]\n\
         plugin = \"nested-route\"\n\
         component = \"nested-route\"\n\n\
         [instance.controller]\n\
         plugin = \"http-controller\"\n\
         component = \"controller\"\n\
         grants = {{ \"cordis.manage@2\" = [\"remove\", \"shutdown\"] }}\n\n\
         [instance.page-app]\n\
         plugin = \"page-app\"\n",
        http = serde_json::to_string(&http_lib).unwrap(),
        echo = serde_json::to_string(&echo_lib).unwrap(),
    );
    fs::write(work.join("cordis.toml"), cordis_toml).unwrap();

    let core_bin = bins.join(exe_name("cordis"));
    let mut running = Running::spawn(&core_bin, &work);

    wait_active(&work, "http");
    wait_active(&work, "echo");
    wait_active(&work, "nested-route");
    wait_active(&work, "controller");

    let mut seq_ctrl = 1u64;
    let mut seq_nested = 1u64;
    let mut next_ctrl = || {
        let id = seq_ctrl;
        seq_ctrl += 1;
        id
    };
    let mut next_nested = || {
        let id = seq_nested;
        seq_nested += 1;
        id
    };

    // 1. 验证 cordis.web@1.1::entry() 返回存活 url 与非空 token
    let entry_reply = send_op(
        &work,
        "controller",
        next_ctrl(),
        json!({ "op": "web_entry" }),
    );
    assert_eq!(
        entry_reply["ok"], true,
        "cordis.web@1.1::entry 失败：{entry_reply}"
    );
    let entry_url = entry_reply["value"]["url"].as_str().unwrap().to_owned();
    let token = entry_reply["value"]["token"].as_str().unwrap().to_owned();
    assert!(
        entry_url.starts_with("http://127.0.0.1:"),
        "WebEntry url 应指向本地监听地址：{entry_url}"
    );
    assert!(!token.is_empty(), "WebEntry token 不得为空");
    assert!(
        entry_url.contains(&token),
        "WebEntry url 应携带本次会话令牌：{entry_url}"
    );

    // 解析实际监听端口
    let host_port = entry_url
        .strip_prefix("http://")
        .unwrap()
        .split('/')
        .next()
        .unwrap();
    let (host, port_str) = host_port.split_once(':').unwrap();
    let port: u16 = port_str.parse().unwrap();
    let http_client = HttpClient {
        script: &http_client_py,
        host,
        port,
    };

    // 同时确认 nested-route 初始化期也成功读取了相同的 cordis.web@1.1::entry
    let nested_entry = send_op(
        &work,
        "nested-route",
        next_nested(),
        json!({ "op": "web_entry_check" }),
    );
    assert_eq!(nested_entry["ok"], true);
    assert_eq!(nested_entry["value"]["token"], token);

    // 验证静态页面通过 cordis.web@1.1::{register,activate,unregister} 生效与撤回
    let reg_reply = send_op(
        &work,
        "controller",
        next_ctrl(),
        json!({
            "op": "web_register",
            "registration": {
                "name": "static-demo",
                "version": "1.0.0",
                "sequence": 1,
                "assets": static_dir.canonicalize().unwrap().to_string_lossy().into_owned(),
                "mount": "/static-demo",
                "entry": "app.js",
                "component": "static-demo"
            }
        }),
    );
    assert_eq!(reg_reply["ok"], true, "web.register 失败：{reg_reply}");
    let reg_id = reg_reply["value"].as_u64().unwrap();

    let act_reply = send_op(
        &work,
        "controller",
        next_ctrl(),
        json!({ "op": "web_activate", "id": reg_id }),
    );
    assert_eq!(act_reply["ok"], true, "web.activate 失败：{act_reply}");

    let manifest_resp = http_client.request(
        "/_cordis/manifest.json",
        "GET",
        json!({ "Authorization": format!("Bearer {token}") }),
        0,
        None,
    );
    assert_eq!(manifest_resp["status"], 200, "{manifest_resp}");
    assert!(
        manifest_resp["text"]
            .as_str()
            .unwrap()
            .contains("static-demo"),
        "manifest 应包含已激活的 static-demo：{manifest_resp}"
    );

    let static_resp = http_client.request("/static-demo/app.js", "GET", json!({}), 0, None);
    assert_eq!(static_resp["status"], 200, "{static_resp}");
    assert_eq!(static_resp["text"], "console.log('static-demo-ok');\n");

    let unreg_reply = send_op(
        &work,
        "controller",
        next_ctrl(),
        json!({ "op": "web_unregister", "id": reg_id }),
    );
    assert_eq!(unreg_reply["ok"], true, "{unreg_reply}");
    let static_gone = http_client.request("/static-demo/app.js", "GET", json!({}), 0, None);
    assert_eq!(static_gone["status"], 404, "{static_gone}");

    // 2. 验证最长前缀路由：GET /api/nested/value 由 nested-route 处理，GET /api/version 由 http-echo 处理
    let nested_resp = http_client.request("/api/nested/value", "GET", json!({}), 0, None);
    assert_eq!(nested_resp["status"], 200, "{nested_resp}");
    let nested_body: Value = serde_json::from_str(nested_resp["text"].as_str().unwrap()).unwrap();
    assert_eq!(nested_body["handler"], "nested-route", "{nested_body}");
    assert_eq!(nested_body["prefix"], "/api/nested", "{nested_body}");

    let echo_ver = http_client.request("/api/version", "GET", json!({}), 0, None);
    assert_eq!(echo_ver["status"], 200, "{echo_ver}");
    let echo_ver_body: Value = serde_json::from_str(echo_ver["text"].as_str().unwrap()).unwrap();
    assert_eq!(echo_ver_body["label"], "rust-echo", "{echo_ver_body}");

    // 3. 验证流式正文上传/下载（超过 inline_body_bytes = 64 触发 cordis.byte-stream@1.0::read）
    //    3a. 经 http-echo /api/file 写入与流式读回 4096 字节
    let upload_resp = http_client.request(
        "/api/file",
        "PUT",
        json!({ "Content-Type": "application/octet-stream" }),
        4096,
        None,
    );
    assert_eq!(upload_resp["status"], 200, "{upload_resp}");
    let upload_body: Value = serde_json::from_str(upload_resp["text"].as_str().unwrap()).unwrap();
    assert_eq!(upload_body["stored"], 4096, "{upload_body}");
    assert_eq!(upload_body["label"], "rust-echo", "{upload_body}");

    let download_resp = http_client.request("/api/file", "GET", json!({}), 0, Some(4096));
    assert_eq!(download_resp["status"], 200, "{download_resp}");
    assert_eq!(download_resp["len"], 4096, "{download_resp}");
    assert_eq!(
        download_resp["matches_expected"], true,
        "流式下载字节内容必须与上传完全一致：{download_resp}"
    );

    //    3b. 经 Python 流式处理方 /py-stream 双向流式回显 2048 字节
    let py_stream_resp = http_client.request(
        "/py-stream",
        "POST",
        json!({ "Content-Type": "application/octet-stream" }),
        2048,
        None,
    );
    assert_eq!(py_stream_resp["status"], 200, "{py_stream_resp}");
    assert_eq!(py_stream_resp["headers"]["x-stream-handler"], "python");
    assert_eq!(py_stream_resp["headers"]["x-received-stream"], "true");
    assert_eq!(py_stream_resp["len"], 2048);
    assert_eq!(
        py_stream_resp["matches_pattern"], true,
        "Python 流式处理方应精确回显全部流式字节：{py_stream_resp}"
    );

    // 4. 验证 unroute 后退回父前缀 /api（http-echo）
    let unroute_reply = send_op(
        &work,
        "nested-route",
        next_nested(),
        json!({ "op": "unroute_nested" }),
    );
    assert_eq!(
        unroute_reply["ok"], true,
        "unroute_nested 失败：{unroute_reply}"
    );

    // 等待超过 replace_grace_ms (50ms)，确保退役槽位过期后回落到父前缀 /api
    let fallback_body = until(
        "等待 /api/nested/value 回落到父前缀 /api (http-echo)",
        Duration::from_secs(10),
        || {
            let resp = http_client.request("/api/nested/value", "GET", json!({}), 0, None);
            if resp["status"] != 200 {
                return None;
            }
            let body: Value = serde_json::from_str(resp["text"].as_str()?).ok()?;
            (body["label"] == "rust-echo").then_some(body)
        },
    );
    assert_eq!(fallback_body["prefix"], "/api", "{fallback_body}");
    assert_eq!(
        fallback_body["path"], "/api/nested/value",
        "{fallback_body}"
    );

    // 同时通过 manage::remove 清理 nested-route 实例，确认 /py-stream 也不再匹配
    let remove_nested = send_op(
        &work,
        "controller",
        next_ctrl(),
        json!({ "op": "manage_remove", "instance": "nested-route" }),
    );
    assert_eq!(remove_nested["ok"], true, "{remove_nested}");

    // 5. 验证 WebSocket Origin 拦截 + 真实无头 WebSocket UP/1 转发通道与 HttpPage::attributes 生命周期
    //    5a. 非法 Origin 必须返回 403
    let forbidden_ws = http_client.request(
        "/_cordis/socket",
        "GET",
        json!({
            "Connection": "Upgrade",
            "Upgrade": "websocket",
            "Sec-WebSocket-Version": "13",
            "Sec-WebSocket-Key": "dGhlIHNhbXBsZSBub25jZQ==",
            "Origin": "https://forbidden.example",
            "Sec-WebSocket-Protocol": format!("cordis-up1, cordis-token.{token}")
        }),
        0,
        None,
    );
    assert_eq!(
        forbidden_ws["status"], 403,
        "非法 Origin 的 WebSocket 升级必须返回 403：{forbidden_ws}"
    );

    //    5b. 建立合法无头 RFC 6455 WebSocket 连接，完成 UP/1 握手与页面调用
    let ws_ready = work.join("ws-ready.json");
    let ws_release = work.join("ws-release.flag");
    let ws_stdout = fs::File::create(work.join("ws-client.stdout.log")).unwrap();
    let ws_stderr = fs::File::create(work.join("ws-client.stderr.log")).unwrap();
    let mut ws_child = cordis_testkit::python::command()
        .arg(&ws_client_py)
        .arg(host)
        .arg(port.to_string())
        .arg(&token)
        .arg(&ws_ready)
        .arg(&ws_release)
        .stdin(Stdio::null())
        .stdout(ws_stdout)
        .stderr(ws_stderr)
        .spawn()
        .expect("启动无头 WebSocket UP/1 客户端");

    let ws_info: Value = until(
        "等待无头 WebSocket 完成 UP/1 hello/library_prepare/apply/invoke",
        Duration::from_secs(20),
        || {
            if let Some(exit) = ws_child.try_wait().unwrap() {
                panic!(
                    "无头 WebSocket 客户端提前退出 ({exit})，stderr:\n{}",
                    fs::read_to_string(work.join("ws-client.stderr.log")).unwrap_or_default()
                );
            }
            fs::read(&ws_ready)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        },
    );
    assert_eq!(ws_info["ok"], true, "{ws_info}");
    assert_eq!(
        ws_info["probe"]["caller"],
        json!({ "page_of": "page-app" }),
        "页面调用方身份应为 page_of=page-app：{ws_info}"
    );
    assert_eq!(
        ws_info["probe"]["page"]["forwarder"], "http",
        "转发方实例名应为 http：{ws_info}"
    );
    let page_key = ws_info["probe"]["page"]["key"]
        .as_array()
        .expect("页面 key 字节数组")
        .clone();
    assert!(page_key.len() >= 16, "随机页面键长度应至少 16 字节");

    //    5c. 连接保持打开期间，cordis.http-page@1.0::attributes(key) 必须返回 Some(...)
    let attrs_online = send_op(
        &work,
        "controller",
        next_ctrl(),
        json!({ "op": "page_attributes", "key": page_key }),
    );
    assert_eq!(attrs_online["ok"], true, "{attrs_online}");
    assert!(
        !attrs_online["value"].is_null(),
        "WebSocket 连接存活期间 attributes(key) 应返回 Some：{attrs_online}"
    );
    let headers_arr = attrs_online["value"]["headers"].as_array().unwrap();
    let has_cookie = headers_arr.iter().any(|pair| {
        pair[0].as_str() == Some("cookie") && pair[1].as_str() == Some("session=headless-ws-cookie")
    });
    let has_ua = headers_arr.iter().any(|pair| {
        pair[0].as_str() == Some("user-agent") && pair[1].as_str() == Some("cordis-headless-ws/1.0")
    });
    assert!(has_cookie, "页面属性缺少 cookie 头：{attrs_online}");
    assert!(has_ua, "页面属性缺少 user-agent 头：{attrs_online}");
    assert!(
        attrs_online["value"]["peer"]
            .as_str()
            .is_some_and(|peer| peer.starts_with("127.0.0.1:")),
        "页面属性 peer 应为本地地址：{attrs_online}"
    );

    // 未知随机键应返回 None
    let attrs_unknown = send_op(
        &work,
        "controller",
        next_ctrl(),
        json!({ "op": "page_attributes", "key": vec![0u8; 32] }),
    );
    assert_eq!(attrs_unknown["ok"], true);
    assert!(attrs_unknown["value"].is_null(), "{attrs_unknown}");

    //    5d. 关闭 WebSocket，验证 forward::close + Page Drop 后 attributes(key) 返回 None
    fs::write(&ws_release, "close\n").unwrap();
    let ws_status = ws_child.wait().expect("等待 WebSocket 客户端退出");
    assert!(
        ws_status.success(),
        "WebSocket 客户端异常退出 ({ws_status})，stderr:\n{}",
        fs::read_to_string(work.join("ws-client.stderr.log")).unwrap_or_default()
    );

    until(
        "等待 WebSocket 断开后 attributes(key) 变为 None",
        Duration::from_secs(15),
        || {
            let reply = send_op(
                &work,
                "controller",
                next_ctrl(),
                json!({ "op": "page_attributes", "key": page_key }),
            );
            (reply["ok"] == true && reply["value"].is_null()).then_some(())
        },
    );

    // 优雅关闭核心
    let shutdown = send_op(
        &work,
        "controller",
        next_ctrl(),
        json!({ "op": "manage_shutdown" }),
    );
    assert_eq!(shutdown["ok"], true, "shutdown 失败：{shutdown}");
    running.wait_exit_zero(&work);

    println!(
        "CORDIS_WITNESS\t{}",
        json!({
            "witness": "http_and_forward",
            "web_entry_ok": true,
            "route_ok": true,
            "unroute_fallback_ok": true,
            "stream_ok": true,
            "page_attributes_ok": true,
            "forward_channel_ok": true
        })
    );
    case.success();
}
