//! Web 生命周期与真实 TLS (`wss://`) 握手、Origin 防护与断连清理端到端验证：
//! - 启动真实 `cordis` + `cordis-host` + `cordis-http`（`forwarder = true`、`public_origins`）与静态 web 插件 `web-probe`；
//! - 使用 `openssl` 生成临时自签证书，并运行零外部依赖 Python stdlib TLS 反向代理终止 `wss://127.0.0.1:<tls_port>`；
//! - 使用纯 Python stdlib (`ssl` + `socket` + RFC6455 + CBOR UP/1) 客户端依次验证：
//!   1. 明文 `ws://` 合法 `Origin: http://127.0.0.1:<http_port>` -> `101 Switching Protocols`、收到真实 UP/1 `hello` 二进制帧并干净关闭；
//!   2. 伪造 `Origin: https://evil.example`（分别经 `ws://` 与 `wss://`）-> HTTP `403` 拒绝；
//!   3. 真实 TLS `wss://127.0.0.1:<tls_port>/_cordis/socket`（校验临时 CA 证书 + `Origin: https://127.0.0.1:<tls_port>`）->
//!      `101 Switching Protocols`、收到 UP/1 `hello`、发送真实二进制 UP/1 `hello` 响应帧、收到核心下发的 `library_prepare` 二进制帧，随后干净关闭；
//! - 验证断连后无残留 `web-*-probe` 页面子实例，并向 `cordis` 发送 `SIGTERM` 确认以退出码 0 优雅结束。

use cordis_testkit::{
    build::{shared_build_lock, shared_target_dir, snapshot_artifacts},
    cleanup::TestGuard,
};
use serde_json::Value;
use std::{
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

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

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("解析工作区根目录")
}

fn reserve_two_ports() -> (u16, u16) {
    let first = TcpListener::bind("127.0.0.1:0").expect("分配本地 HTTP 端口");
    let second = TcpListener::bind("127.0.0.1:0").expect("分配本地 TLS 端口");
    let http_port = first.local_addr().unwrap().port();
    let tls_port = second.local_addr().unwrap().port();
    assert_ne!(http_port, tls_port, "两个测试端口应互不相同");
    drop(first);
    drop(second);
    (http_port, tls_port)
}

fn run_checked(command: &mut Command, log_path: &Path) -> String {
    let output = command
        .output()
        .unwrap_or_else(|err| panic!("执行命令失败 {command:?}: {err}"));
    let mut combined = output.stdout.clone();
    combined.extend_from_slice(&output.stderr);
    fs::write(log_path, &combined).unwrap();
    assert!(
        output.status.success(),
        "命令退出失败 {command:?} ({})\n{}",
        output.status,
        String::from_utf8_lossy(&combined)
    );
    String::from_utf8(output.stdout).expect("UTF-8 命令输出")
}

fn build_artifacts(root: &Path, guard: &TestGuard, log_dir: &Path) -> PathBuf {
    let _lock = shared_build_lock(root).expect("获取共享编译锁");
    let target_dir = shared_target_dir(root);
    run_checked(
        Command::new(env!("CARGO"))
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
                "--target-dir",
            ])
            .arg(&target_dir),
        &log_dir.join("build-web-wss.log"),
    );
    let cordis_bin = exe_name("cordis");
    let host_bin = exe_name("cordis-host");
    let http_lib = lib_name("cordis_http");
    snapshot_artifacts(
        guard,
        "web-wss-bins",
        "debug",
        &[&cordis_bin, &host_bin, &http_lib],
    )
    .expect("快照 web-wss 产物")
}

struct RunningCore(Option<Child>);

impl RunningCore {
    fn spawn(cordis_bin: &Path, work: &Path) -> Self {
        let stdout_log = fs::File::create(work.join("core.stdout.log")).unwrap();
        let stderr_log = fs::File::create(work.join("core.stderr.log")).unwrap();
        let child = Command::new(cordis_bin)
            .current_dir(work)
            .args(["run", "--config", "cordis.toml"])
            .stdin(Stdio::null())
            .stdout(stdout_log)
            .stderr(stderr_log)
            .spawn()
            .expect("启动 cordis 核心");
        Self(Some(child))
    }

    fn pid(&self) -> u32 {
        self.0.as_ref().expect("核心仍在运行").id()
    }

    fn ensure_alive(&mut self, work: &Path) {
        if let Some(status) = self.0.as_mut().unwrap().try_wait().unwrap() {
            panic!(
                "cordis 提前退出 ({status})\nstdout:\n{}\nstderr:\n{}",
                fs::read_to_string(work.join("core.stdout.log")).unwrap_or_default(),
                fs::read_to_string(work.join("core.stderr.log")).unwrap_or_default(),
            );
        }
    }

    fn terminate_and_assert_clean(&mut self, work: &Path) {
        let child = self.0.as_mut().expect("核心仍在运行");
        let pid = child.id();
        #[cfg(unix)]
        {
            let status = Command::new("/bin/kill")
                .args(["-TERM", &pid.to_string()])
                .status()
                .expect("向 cordis 发送 SIGTERM");
            assert!(status.success(), "发送 SIGTERM 失败：{status}");
        }
        #[cfg(not(unix))]
        {
            let _ = pid;
            let _ = child.kill();
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(exit) = child.try_wait().unwrap() {
                self.0 = None;
                assert!(
                    exit.success(),
                    "cordis 收到 SIGTERM 后未以 0 退出 ({exit})\nstdout:\n{}\nstderr:\n{}",
                    fs::read_to_string(work.join("core.stdout.log")).unwrap_or_default(),
                    fs::read_to_string(work.join("core.stderr.log")).unwrap_or_default(),
                );
                return;
            }
            assert!(
                Instant::now() < deadline,
                "等待 cordis 有序退出超时\nstderr:\n{}",
                fs::read_to_string(work.join("core.stderr.log")).unwrap_or_default(),
            );
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for RunningCore {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0
            && child.try_wait().ok().flatten().is_none()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

const WSS_PROBE_SCRIPT: &str = r#"
import base64
import hashlib
import http.client
import json
import os
import socket
import ssl
import struct
import sys
import threading

HTTP_PORT = int(sys.argv[1])
TLS_PORT = int(sys.argv[2])
CERT_PATH = sys.argv[3]
KEY_PATH = sys.argv[4]
RESULT_PATH = sys.argv[5]

WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


# --- 极简纯 stdlib CBOR 编解码（覆盖 UP/1 报文全部类型，含不定长集合） ---
def cbor_encode(value):
    if value is None:
        return b"\xf6"
    if value is False:
        return b"\xf4"
    if value is True:
        return b"\xf5"
    if isinstance(value, int):
        if value >= 0:
            return _cbor_head(0, value)
        return _cbor_head(1, -1 - value)
    if isinstance(value, bytes):
        return _cbor_head(2, len(value)) + value
    if isinstance(value, str):
        raw = value.encode("utf-8")
        return _cbor_head(3, len(raw)) + raw
    if isinstance(value, (list, tuple)):
        return _cbor_head(4, len(value)) + b"".join(cbor_encode(x) for x in value)
    if isinstance(value, dict):
        return _cbor_head(5, len(value)) + b"".join(
            cbor_encode(k) + cbor_encode(v) for k, v in value.items()
        )
    raise TypeError(f"unsupported CBOR value: {type(value)!r}")


def _cbor_head(major, n):
    prefix = major << 5
    if n < 24:
        return bytes([prefix | n])
    if n < 0x100:
        return struct.pack(">BB", prefix | 24, n)
    if n < 0x10000:
        return struct.pack(">BH", prefix | 25, n)
    if n < 0x100000000:
        return struct.pack(">BI", prefix | 26, n)
    return struct.pack(">BQ", prefix | 27, n)


def cbor_decode(data):
    val, offset = _cbor_read(data, 0)
    if offset != len(data):
        raise ValueError(f"trailing CBOR bytes: {len(data) - offset}")
    return val


def _cbor_arg(data, pos, ai):
    if ai < 24:
        return ai, pos
    if ai == 24:
        return data[pos], pos + 1
    if ai == 25:
        return struct.unpack(">H", data[pos : pos + 2])[0], pos + 2
    if ai == 26:
        return struct.unpack(">I", data[pos : pos + 4])[0], pos + 4
    if ai == 27:
        return struct.unpack(">Q", data[pos : pos + 8])[0], pos + 8
    raise ValueError(f"unsupported CBOR ai={ai}")


def _cbor_read(data, pos):
    initial = data[pos]
    pos += 1
    major = initial >> 5
    ai = initial & 0x1F
    if major == 0:
        return _cbor_arg(data, pos, ai)
    if major == 1:
        n, pos = _cbor_arg(data, pos, ai)
        return -1 - n, pos
    if major == 2:
        n, pos = _cbor_arg(data, pos, ai)
        return data[pos : pos + n], pos + n
    if major == 3:
        n, pos = _cbor_arg(data, pos, ai)
        return data[pos : pos + n].decode("utf-8"), pos + n
    if major == 4:
        if ai == 31:
            items = []
            while data[pos] != 0xFF:
                item, pos = _cbor_read(data, pos)
                items.append(item)
            return items, pos + 1
        n, pos = _cbor_arg(data, pos, ai)
        items = []
        for _ in range(n):
            item, pos = _cbor_read(data, pos)
            items.append(item)
        return items, pos
    if major == 5:
        if ai == 31:
            out = {}
            while data[pos] != 0xFF:
                k, pos = _cbor_read(data, pos)
                v, pos = _cbor_read(data, pos)
                out[k] = v
            return out, pos + 1
        n, pos = _cbor_arg(data, pos, ai)
        out = {}
        for _ in range(n):
            k, pos = _cbor_read(data, pos)
            v, pos = _cbor_read(data, pos)
            out[k] = v
        return out, pos
    if major == 6:
        tag, pos = _cbor_arg(data, pos, ai)
        inner, pos = _cbor_read(data, pos)
        return ("tag", tag, inner), pos
    if major == 7:
        if ai == 20:
            return False, pos
        if ai == 21:
            return True, pos
        if ai in (22, 23):
            return None, pos
        if ai == 25:
            return struct.unpack(">e", data[pos : pos + 2])[0], pos + 2
        if ai == 26:
            return struct.unpack(">f", data[pos : pos + 4])[0], pos + 4
        if ai == 27:
            return struct.unpack(">d", data[pos : pos + 8])[0], pos + 8
        raise ValueError(f"unsupported CBOR simple ai={ai}")
    raise ValueError(f"unsupported CBOR major={major}")


# --- 零依赖本地 TLS 反向代理（将真实 TLS 连接的字节流透明转发到 cordis-http） ---
class TlsProxy:
    def __init__(self, listen_port, upstream_port, cert_path, key_path):
        self.listen_port = listen_port
        self.upstream_port = upstream_port
        self.ssl_ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        self.ssl_ctx.load_cert_chain(certfile=cert_path, keyfile=key_path)
        self.stop_event = threading.Event()
        self.server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.server.bind(("127.0.0.1", listen_port))
        self.server.listen(16)
        self.server.settimeout(0.2)
        self.threads = []
        self.accept_thread = threading.Thread(target=self._accept_loop, daemon=True)

    def start(self):
        self.accept_thread.start()

    def stop(self):
        self.stop_event.set()
        try:
            self.server.close()
        except OSError:
            pass
        self.accept_thread.join(timeout=3)
        for t in self.threads:
            t.join(timeout=2)

    def _accept_loop(self):
        while not self.stop_event.is_set():
            try:
                raw, _ = self.server.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            t = threading.Thread(target=self._handle_client, args=(raw,), daemon=True)
            t.start()
            self.threads.append(t)

    def _pipe(self, src, dst):
        try:
            while True:
                chunk = src.recv(65536)
                if not chunk:
                    break
                dst.sendall(chunk)
        except OSError:
            pass
        finally:
            try:
                dst.shutdown(socket.SHUT_WR)
            except OSError:
                pass

    def _handle_client(self, raw_sock):
        tls_sock = None
        upstream = None
        try:
            tls_sock = self.ssl_ctx.wrap_socket(raw_sock, server_side=True)
            upstream = socket.create_connection(("127.0.0.1", self.upstream_port), timeout=5)
            upstream.settimeout(None)
            tls_sock.settimeout(None)
            t1 = threading.Thread(target=self._pipe, args=(tls_sock, upstream), daemon=True)
            t2 = threading.Thread(target=self._pipe, args=(upstream, tls_sock), daemon=True)
            t1.start()
            t2.start()
            t1.join()
            t2.join()
        except OSError:
            pass
        finally:
            for s in (tls_sock, upstream, raw_sock):
                if s is not None:
                    try:
                        s.close()
                    except OSError:
                        pass


# --- 纯 stdlib RFC6455 WebSocket 客户端 ---
class WsClient:
    def __init__(self, sock, leftover=b""):
        self.sock = sock
        self.buf = bytearray(leftover)

    def _read_exact(self, n):
        while len(self.buf) < n:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise EOFError("WebSocket connection closed while reading frame")
            self.buf.extend(chunk)
        out = bytes(self.buf[:n])
        del self.buf[:n]
        return out

    def send_frame(self, opcode, payload=b""):
        mask = os.urandom(4)
        first = 0x80 | (opcode & 0x0F)
        length = len(payload)
        if length < 126:
            header = struct.pack(">BB", first, 0x80 | length)
        elif length < 65536:
            header = struct.pack(">BBH", first, 0x80 | 126, length)
        else:
            header = struct.pack(">BBQ", first, 0x80 | 127, length)
        masked = bytes(b ^ mask[i & 3] for i, b in enumerate(payload))
        self.sock.sendall(header + mask + masked)

    def recv_binary(self):
        chunks = []
        collecting = False
        while True:
            b0, b1 = self._read_exact(2)
            fin = (b0 & 0x80) != 0
            opcode = b0 & 0x0F
            masked = (b1 & 0x80) != 0
            length = b1 & 0x7F
            if length == 126:
                length = struct.unpack(">H", self._read_exact(2))[0]
            elif length == 127:
                length = struct.unpack(">Q", self._read_exact(8))[0]
            mask = self._read_exact(4) if masked else None
            payload = self._read_exact(length)
            if mask is not None:
                payload = bytes(b ^ mask[i & 3] for i, b in enumerate(payload))
            if opcode == 0x9:  # Ping -> Pong
                self.send_frame(0xA, payload)
                continue
            if opcode == 0xA:  # Pong
                continue
            if opcode == 0x8:  # Close
                raise EOFError(f"server sent close frame: {payload!r}")
            if opcode == 0x2:
                chunks = [payload]
                collecting = True
            elif opcode == 0x0 and collecting:
                chunks.append(payload)
            else:
                raise ValueError(f"unexpected WebSocket opcode: {opcode}")
            if fin and collecting:
                return b"".join(chunks)

    def close_clean(self):
        try:
            self.send_frame(0x8, struct.pack(">H", 1000))
        except OSError:
            pass
        try:
            self.sock.close()
        except OSError:
            pass


def ws_handshake(host, port, origin, token, use_tls=False, cafile=None):
    raw = socket.create_connection((host, port), timeout=10)
    tls_version = None
    if use_tls:
        ctx = ssl.create_default_context(cafile=cafile)
        ctx.check_hostname = True
        ctx.verify_mode = ssl.CERT_REQUIRED
        sock = ctx.wrap_socket(raw, server_hostname=host)
        tls_version = sock.version()
    else:
        sock = raw
    sock.settimeout(10)

    key = base64.b64encode(os.urandom(16)).decode("ascii")
    expected_accept = base64.b64encode(
        hashlib.sha1((key + WS_GUID).encode("ascii")).digest()
    ).decode("ascii")
    req = (
        f"GET /_cordis/socket HTTP/1.1\r\n"
        f"Host: {host}:{port}\r\n"
        f"Upgrade: websocket\r\n"
        f"Connection: Upgrade\r\n"
        f"Origin: {origin}\r\n"
        f"Sec-WebSocket-Key: {key}\r\n"
        f"Sec-WebSocket-Version: 13\r\n"
        f"Sec-WebSocket-Protocol: cordis-up1, cordis-token.{token}\r\n"
        f"\r\n"
    ).encode("ascii")
    sock.sendall(req)

    data = b""
    while b"\r\n\r\n" not in data:
        chunk = sock.recv(4096)
        if not chunk:
            break
        data += chunk
    head, _, rest = data.partition(b"\r\n\r\n")
    lines = head.decode("iso-8859-1").split("\r\n")
    status_line = lines[0]
    status_code = int(status_line.split(" ", 2)[1])
    headers = {}
    for line in lines[1:]:
        if ":" in line:
            k, v = line.split(":", 1)
            headers[k.strip().lower()] = v.strip()

    if status_code != 101:
        sock.close()
        return status_code, headers, None, tls_version

    assert headers.get("sec-websocket-accept") == expected_accept, (
        f"Sec-WebSocket-Accept mismatch: {headers!r}"
    )
    assert headers.get("sec-websocket-protocol") == "cordis-up1", (
        f"Sec-WebSocket-Protocol mismatch: {headers!r}"
    )
    return status_code, headers, WsClient(sock, rest), tls_version


def main():
    proxy = TlsProxy(TLS_PORT, HTTP_PORT, CERT_PATH, KEY_PATH)
    proxy.start()
    try:
        # 0. 读取 session.json 并通过真实 HTTPS 验证 manifest.json 鉴权
        conn = http.client.HTTPConnection("127.0.0.1", HTTP_PORT, timeout=10)
        conn.request("GET", "/_cordis/session.json")
        resp = conn.getresponse()
        assert resp.status == 200, f"session.json status={resp.status}"
        session = json.loads(resp.read().decode("utf-8"))
        token = session["token"]
        conn.close()

        tls_ctx = ssl.create_default_context(cafile=CERT_PATH)
        tls_ctx.check_hostname = True
        tls_ctx.verify_mode = ssl.CERT_REQUIRED
        https = http.client.HTTPSConnection("127.0.0.1", TLS_PORT, timeout=10, context=tls_ctx)
        https.request("GET", "/_cordis/manifest.json")
        unauth = https.getresponse()
        unauth.read()
        assert unauth.status == 403, f"expected 403 without bearer token, got {unauth.status}"
        https.request("GET", "/_cordis/manifest.json", headers={"Authorization": f"Bearer {token}"})
        manifest_resp = https.getresponse()
        assert manifest_resp.status == 200, f"manifest.json status={manifest_resp.status}"
        manifest = json.loads(manifest_resp.read().decode("utf-8"))
        https.close()
        assert any(entry.get("name") == "web-probe" for entry in manifest), (
            f"web-probe missing in manifest: {manifest!r}"
        )

        # 1. 明文 ws:// 合法 Origin -> 101 + 收到 UP/1 hello 帧 + 干净关闭
        ws_status, _, ws_client, _ = ws_handshake(
            "127.0.0.1",
            HTTP_PORT,
            f"http://127.0.0.1:{HTTP_PORT}",
            token,
            use_tls=False,
        )
        assert ws_status == 101 and ws_client is not None, f"ws handshake failed: {ws_status}"
        ws_first = cbor_decode(ws_client.recv_binary())
        assert "request" in ws_first and ws_first["request"]["method"] == "hello", (
            f"unexpected ws first frame: {ws_first!r}"
        )
        ws_client.close_clean()

        # 2. 伪造 Origin（ws:// 与 wss:// 均应被 403 拒绝）
        bad_ws_status, _, _, _ = ws_handshake(
            "127.0.0.1",
            HTTP_PORT,
            "https://evil.example",
            token,
            use_tls=False,
        )
        assert bad_ws_status == 403, f"expected 403 for bad ws Origin, got {bad_ws_status}"

        bad_wss_status, _, _, _ = ws_handshake(
            "127.0.0.1",
            TLS_PORT,
            "https://evil.example",
            token,
            use_tls=True,
            cafile=CERT_PATH,
        )
        assert bad_wss_status == 403, f"expected 403 for bad wss Origin, got {bad_wss_status}"

        # 3. 真实 TLS wss:// 合法 public_origins -> 101 + 双向 UP/1 帧交换 + 干净关闭
        wss_status, _, wss_client, tls_version = ws_handshake(
            "127.0.0.1",
            TLS_PORT,
            f"https://127.0.0.1:{TLS_PORT}",
            token,
            use_tls=True,
            cafile=CERT_PATH,
        )
        assert wss_status == 101 and wss_client is not None, f"wss handshake failed: {wss_status}"
        assert tls_version and tls_version.startswith("TLSv1."), f"unexpected TLS version: {tls_version!r}"

        hello_frame = cbor_decode(wss_client.recv_binary())
        assert "request" in hello_frame, f"expected UP/1 request over wss, got {hello_frame!r}"
        hello_req = hello_frame["request"]
        assert hello_req["method"] == "hello", f"expected hello, got {hello_req!r}"
        assert hello_req["params"]["protocol"] == 1, f"unexpected protocol: {hello_req!r}"

        # 发送真实二进制 UP/1 hello 响应帧，触发核心挂载 web-probe 并下发 library_prepare
        hello_reply = {
            "response": {
                "id": hello_req["id"],
                "result": {
                    "ok": {
                        "protocol": 1,
                        "plugins": [],
                    }
                },
            }
        }
        wss_client.send_frame(0x2, cbor_encode(hello_reply))

        next_frame = cbor_decode(wss_client.recv_binary())
        assert "request" in next_frame, f"expected next UP/1 request over wss, got {next_frame!r}"
        next_req = next_frame["request"]
        assert next_req["method"] == "library_prepare", f"expected library_prepare, got {next_req!r}"
        next_path = next_req["params"]["path"]
        assert "web-probe" in next_path, f"expected web-probe in library_prepare path: {next_path!r}"

        # 干净关闭 WebSocket 与 TLS 连接
        wss_client.close_clean()

        report = {
            "ws_ok": True,
            "wss_ok": True,
            "tls_version": tls_version,
            "bad_origin_ws_status": bad_ws_status,
            "bad_origin_wss_status": bad_wss_status,
            "hello_method": hello_req["method"],
            "next_method": next_req["method"],
            "next_path": next_path,
            "manifest_entries": len(manifest),
        }
        with open(RESULT_PATH, "w", encoding="utf-8") as fh:
            json.dump(report, fh, indent=2)
    finally:
        proxy.stop()


if __name__ == "__main__":
    main()
"#;

#[test]
fn web_lifecycle_ws_and_wss_handshake_state_and_cleanup() {
    let root = workspace_root();
    let case = TestGuard::for_package(Path::new(env!("CARGO_MANIFEST_DIR")), "web-wss-e2e");
    let work = case.directory("web-wss-e2e");
    let plugins_dir = work.join("plugins");
    let probe_web_dir = plugins_dir.join("web-probe/web");
    fs::create_dir_all(&probe_web_dir).unwrap();

    let bins = build_artifacts(&root, &case, &work);
    let cordis_bin_name = exe_name("cordis");
    let host_bin_name = exe_name("cordis-host");
    let http_lib_name = lib_name("cordis_http");
    fs::copy(bins.join(&cordis_bin_name), work.join(&cordis_bin_name)).unwrap();
    fs::copy(bins.join(&host_bin_name), work.join(&host_bin_name)).unwrap();
    fs::copy(bins.join(&http_lib_name), plugins_dir.join(&http_lib_name)).unwrap();

    // 注册静态网页插件，确保页面生命周期与 library_prepare 链路完整生效
    fs::write(
        plugins_dir.join("web-probe/cordis-plugin.toml"),
        "name = \"web-probe\"\nversion = \"0.1.0\"\nsocket = \"web\"\n\n[web]\nassets = \"web\"\nmount = \"/probe\"\nentry = \"index.js\"\n",
    )
    .unwrap();
    fs::write(
        probe_web_dir.join("index.js"),
        "export default { apply() {} };\n",
    )
    .unwrap();

    let (http_port, tls_port) = reserve_two_ports();
    fs::write(
        work.join("cordis.toml"),
        format!(
            "requires_core = \"^0.1\"\n\n\
             [runtime]\n\
             plugin_dir = \"plugins\"\n\
             state_dir = \"state\"\n\
             checkpoint_ms = 1000\n\
             confirm_ms = 100\n\n\
             [instance.http]\n\
             plugin = \"http\"\n\
             group = \"http\"\n\
             forwarder = true\n\
             config = {{ listen = \"127.0.0.1:{http_port}\", public_origins = [\"https://127.0.0.1:{tls_port}\"] }}\n\n\
             [instance.probe]\n\
             plugin = \"web-probe\"\n"
        ),
    )
    .unwrap();

    // 生成临时自签证书（绑定 SAN=IP:127.0.0.1，客户端将做完整证书校验）
    let cert_path = work.join("cert.pem");
    let key_path = work.join("key.pem");
    run_checked(
        Command::new("openssl")
            .current_dir(&work)
            .args(["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout"])
            .arg(&key_path)
            .arg("-out")
            .arg(&cert_path)
            .args([
                "-days",
                "1",
                "-subj",
                "/CN=127.0.0.1",
                "-addext",
                "subjectAltName=IP:127.0.0.1",
            ]),
        &work.join("openssl-cert.log"),
    );

    let cordis_bin = work.join(&cordis_bin_name);
    let mut core = RunningCore::spawn(&cordis_bin, &work);
    let expected_pid = core.pid();

    // 等待 http 与 probe 实例均进入 active
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut last_status = String::new();
    let ready = loop {
        core.ensure_alive(&work);
        let output = Command::new(&cordis_bin)
            .current_dir(&work)
            .args(["status", "--config", "cordis.toml"])
            .output()
            .expect("查询 cordis status");
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout).into_owned();
            if let Ok(snap) = serde_json::from_str::<Value>(&text)
                && snap["pid"].as_u64() == Some(u64::from(expected_pid))
                && let Some(instances) = snap["instances"].as_array()
            {
                let ok = ["http", "probe"].iter().all(|name| {
                    instances.iter().any(|item| {
                        item["name"].as_str() == Some(*name)
                            && item["state"].as_str() == Some("active")
                    })
                });
                last_status = text;
                if ok {
                    break true;
                }
            }
        }
        if Instant::now() >= deadline {
            break false;
        }
        thread::sleep(Duration::from_millis(100));
    };
    assert!(
        ready,
        "http/probe 未进入 active\n最后 status:\n{last_status}\nstderr:\n{}",
        fs::read_to_string(work.join("core.stderr.log")).unwrap_or_default()
    );

    // 运行零依赖 Python stdlib TLS 反向代理 + RFC6455/UP1 客户端探测
    let probe_script = work.join("wss_probe.py");
    let result_path = work.join("wss-result.json");
    fs::write(&probe_script, WSS_PROBE_SCRIPT).unwrap();
    run_checked(
        cordis_testkit::python::command()
            .current_dir(&work)
            .arg(&probe_script)
            .arg(http_port.to_string())
            .arg(tls_port.to_string())
            .arg(&cert_path)
            .arg(&key_path)
            .arg(&result_path),
        &work.join("wss-probe.log"),
    );

    let report: Value =
        serde_json::from_str(&fs::read_to_string(&result_path).unwrap()).expect("解析探测报告");
    assert_eq!(report["ws_ok"], Value::Bool(true));
    assert_eq!(report["wss_ok"], Value::Bool(true));
    assert_eq!(report["bad_origin_ws_status"], Value::from(403));
    assert_eq!(report["bad_origin_wss_status"], Value::from(403));
    assert_eq!(report["hello_method"], Value::from("hello"));
    assert_eq!(report["next_method"], Value::from("library_prepare"));

    // 验证断连后页面子实例已清理且核心主体保持健康
    let cleanup_deadline = Instant::now() + Duration::from_secs(10);
    let cleaned = loop {
        core.ensure_alive(&work);
        let output = Command::new(&cordis_bin)
            .current_dir(&work)
            .args(["status", "--config", "cordis.toml"])
            .output()
            .expect("查询断连后 cordis status");
        if output.status.success()
            && let Ok(snap) = serde_json::from_slice::<Value>(&output.stdout)
            && let Some(instances) = snap["instances"].as_array()
        {
            let has_page_child = instances.iter().any(|item| {
                item["name"]
                    .as_str()
                    .is_some_and(|name| name.starts_with("web-"))
            });
            let core_healthy = ["http", "probe"].iter().all(|name| {
                instances.iter().any(|item| {
                    item["name"].as_str() == Some(*name) && item["state"].as_str() == Some("active")
                })
            });
            if !has_page_child && core_healthy {
                fs::write(work.join("post-disconnect-status.json"), &output.stdout).unwrap();
                break true;
            }
        }
        if Instant::now() >= cleanup_deadline {
            break false;
        }
        thread::sleep(Duration::from_millis(100));
    };
    assert!(cleaned, "WebSocket 断连后未观察到干净状态");

    // SIGTERM 优雅关闭核心并断言退出码 0
    core.terminate_and_assert_clean(&work);

    println!(
        "CORDIS_WITNESS\t{{\"witness\":\"web_wss_lifecycle\",\"ws_ok\":true,\"wss_ok\":true,\"bad_origin_rejected\":true,\"disconnect_cleanup_ok\":true}}"
    );
    case.success();
}
