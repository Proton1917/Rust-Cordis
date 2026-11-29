//! E4 验收标准 1：
//! 启动真实 `cordis` 核心、`cordis-mcp`（JSON-RPC 2.0 MCP Server）、Rust 原生工具（`rust_sum`）
//! 与 Python 工具插件（`py_format` v1）；经真实 MCP JSON-RPC 客户端调用两语言工具后，
//! 通过 `cordis.manage@2` 将 Python 工具插件热替换为 v2，验证无需重启 MCP 客户端即可立即生效。

use bytes::Bytes;
use cordis_testkit::cleanup::TestGuard;
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tokio::net::TcpStream;

struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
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
    let output = Command::new("cargo")
        .current_dir(root)
        .args([
            "build",
            "-p",
            "cordis-runtime",
            "-p",
            "cordis-host",
            "-p",
            "cordis-mcp",
            "--target-dir",
        ])
        .arg(&target_dir)
        .output()
        .expect("构建 MCP E2E 产物");
    assert!(
        output.status.success(),
        "构建失败：\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let mcp_lib = lib_name("cordis_mcp");
    cordis_testkit::build::snapshot_artifacts(
        guard,
        "mcp-e2e-bins",
        "debug",
        &["cordis", "cordis-host", &mcp_lib],
    )
    .unwrap()
}

async fn mcp_rpc(addr: &str, id: u64, method: &str, params: Value) -> Value {
    let (status, bytes) = mcp_post(
        addr,
        json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    serde_json::from_slice(&bytes).expect("解析 JSON-RPC 响应")
}

async fn mcp_post(addr: &str, message: Value) -> (StatusCode, Bytes) {
    let stream = TcpStream::connect(addr).await.expect("连接 MCP HTTP 服务");
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("HTTP 握手");
    let driver = tokio::spawn(async move {
        let _ = conn.await;
    });

    let body = serde_json::to_vec(&message).unwrap();
    let req = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header(http::header::HOST, addr)
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body)))
        .unwrap();
    let resp = sender.send_request(req).await.expect("发送 MCP 请求");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    driver.abort();
    (status, bytes)
}

fn write_py_tool(dir: &Path, python_exe: &str, sdk_dir: &Path, version: &str, tag: &str) {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("cordis-plugin.toml"),
        format!(
            "name = \"py-tool\"\nversion = \"{version}\"\nsocket = \"process\"\nprotocol = 1\ncommand = [{}, \"-u\", \"main.py\"]\n",
            serde_json::to_string(python_exe).unwrap()
        ),
    )
    .unwrap();
    let script = format!(
        r#"import json, sys
sys.path.insert(0, {sdk})
from cordis_sdk import Component, run
import cordis_sdk.wit as wit

class ToolBinding:
    Tagged = wit.Tagged
    SCHEMA = {{
        "services": [{{
            "interface": "cordis.mcp-tool@1.0",
            "class": "McpTool",
            "methods": [{{"name": "invoke"}}],
        }}]
    }}
    @staticmethod
    async def dispatch(provider, transport, interface, method, args):
        if method == "invoke":
            parsed = json.loads(args[0]) if args and args[0] else {{}}
            text = str(parsed.get("text", ""))
            return {{
                "content_json": json.dumps({{"formatted": f"{tag}:{{text}}", "version": "{version}"}}),
                "is_error": False,
            }}
        raise RuntimeError(f"unknown method {{method}}")

async def apply(ctx, config):
    mcp = await ctx.get("cordis.mcp@1.0", wit)
    spec = {{
        "name": "py_format",
        "description": "Format text in Python ({version})",
        "input_schema_json": json.dumps({{"type": "object", "properties": {{"text": {{"type": "string"}}}}}}),
    }}
    handler_tag = ctx.service("cordis.mcp-tool@1.0", object(), ToolBinding)
    reg_id = await mcp.invoke("cordis.mcp@1.0", "register_tool", [spec, handler_tag])

    async def body(scope):
        async def cleanup(_c):
            try:
                await mcp.invoke("cordis.mcp@1.0", "unregister_tool", [reg_id])
            except Exception:
                pass
            mcp.close()
        await scope.defer(cleanup)

    await ctx.effect(body, "py-mcp-tool")

run("py-tool", [Component(name="py-tool", inject={{"cordis.mcp@1.0": True}}, apply=apply)], version="{version}")
"#,
        sdk = serde_json::to_string(&sdk_dir.to_string_lossy().into_owned()).unwrap(),
    );
    fs::write(dir.join("main.py"), script).unwrap();
}

#[tokio::test]
async fn mcp_exposes_rust_and_python_tools_and_hot_swaps_without_client_restart() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let case = TestGuard::for_package(Path::new(env!("CARGO_MANIFEST_DIR")), "mcp-e2e");
    let work = case.directory("mcp-e2e");
    fs::create_dir_all(work.join("plugins")).unwrap();

    let bins = build_artifacts(&root, &case);
    let python_exe = resolve_python();
    let sdk_dir = root.join("sdks/python").canonicalize().unwrap();

    let mcp_lib = lib_name("cordis_mcp");
    fs::copy(bins.join(&mcp_lib), work.join("plugins").join(&mcp_lib)).unwrap();

    write_py_tool(
        &work.join("plugins/py-tool"),
        &python_exe,
        &sdk_dir,
        "0.1.0",
        "v1",
    );
    let py_v2_dir = work.join("py-tool-v2");
    write_py_tool(&py_v2_dir, &python_exe, &sdk_dir, "0.2.0", "v2");

    // 触发文件：测试主线程写该文件时，控制插件将 py-tool 热替换为 v2
    let swap_trigger = work.join("trigger-swap.txt");
    let swap_done = work.join("swap-done.json");
    let ctrl_dir = work.join("plugins/swapper");
    fs::create_dir_all(&ctrl_dir).unwrap();
    fs::write(
        ctrl_dir.join("cordis-plugin.toml"),
        format!(
            "name = \"swapper\"\nversion = \"0.1.0\"\nsocket = \"process\"\nprotocol = 1\ncommand = [{}, \"-u\", \"main.py\"]\n",
            serde_json::to_string(&python_exe).unwrap()
        ),
    )
    .unwrap();
    fs::write(
        ctrl_dir.join("main.py"),
        format!(
            r#"import asyncio, json, pathlib, sys
sys.path.insert(0, {sdk})
from cordis_sdk import Component, run
import cordis_sdk.wit as wit

TRIGGER = pathlib.Path({trigger})
DONE = pathlib.Path({done})
V2_DIR = {v2}

async def loop_watch(ctx):
    manage = await ctx.get("cordis.manage@2.0", wit)
    try:
        while not TRIGGER.exists():
            await asyncio.sleep(0.05)
        ref = await manage.invoke("cordis.manage@2.0", "install", [V2_DIR])
        ticket = await manage.invoke("cordis.manage@2.0", "replace", ["py-tool", ref])
        outcome = None
        for _ in range(400):
            outcome = await manage.invoke("cordis.manage@2.0", "result", [ticket["id"]])
            if outcome and outcome.get("state") != "pending":
                break
            await asyncio.sleep(0.05)
        tmp = DONE.with_suffix(".tmp")
        tmp.write_text(json.dumps(outcome, ensure_ascii=False), encoding="utf-8")
        tmp.replace(DONE)
    finally:
        manage.close()

async def apply(ctx, config):
    await ctx.task(lambda: loop_watch(ctx), "mcp-swapper")

run("swapper", [Component(name="swapper", inject={{"cordis.manage@2.0": True}}, apply=apply)], version="0.1.0")
"#,
            sdk = serde_json::to_string(&sdk_dir.to_string_lossy().into_owned()).unwrap(),
            trigger = serde_json::to_string(&swap_trigger.to_string_lossy().into_owned()).unwrap(),
            done = serde_json::to_string(&swap_done.to_string_lossy().into_owned()).unwrap(),
            v2 = serde_json::to_string(&py_v2_dir.to_string_lossy().into_owned()).unwrap(),
        ),
    )
    .unwrap();

    let listen_file = work.join("mcp-listen.txt");
    let cordis_toml = format!(
        "format_version = 2\n\
         requires_core = \">=0.1.10,<0.2.0\"\n\n\
         [runtime]\n\
         plugin_dir = \".cordis/plugins\"\n\
         source_dirs = [\"plugins\"]\n\
         invoke_timeout_ms = 30000\n\n\
         [instance.mcp]\n\
         plugin = {mcp}\n\
         component = \"mcp-server\"\n\
         config = {{ listen = \"127.0.0.1:0\", listen_file = {lf} }}\n\n\
         [instance.rust-math]\n\
         plugin = {mcp}\n\
         component = \"rust-math-tool\"\n\n\
         [instance.py-tool]\n\
         plugin = \"py-tool\"\n\
         component = \"py-tool\"\n\n\
         [instance.swapper]\n\
         plugin = \"swapper\"\n\
         component = \"swapper\"\n\
         grants = {{ \"cordis.manage@2\" = [\"install\", \"replace\"] }}\n",
        mcp = serde_json::to_string(&mcp_lib).unwrap(),
        lf = serde_json::to_string(&listen_file.to_string_lossy().into_owned()).unwrap(),
    );
    fs::write(work.join("cordis.toml"), cordis_toml).unwrap();

    let core_bin = bins.join(exe_name("cordis"));
    let stdout_log = fs::File::create(work.join("core.stdout.log")).unwrap();
    let stderr_log = fs::File::create(work.join("core.stderr.log")).unwrap();
    let mut running = Running(
        Command::new(&core_bin)
            .current_dir(&work)
            .arg("run")
            .stdin(Stdio::null())
            .stdout(stdout_log)
            .stderr(stderr_log)
            .spawn()
            .expect("启动 cordis 核心"),
    );

    let deadline = Instant::now() + Duration::from_secs(30);
    while !listen_file.is_file() {
        assert!(running.0.try_wait().unwrap().is_none(), "核心提前退出");
        assert!(Instant::now() < deadline, "等待 MCP 监听地址超时");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let mcp_addr = fs::read_to_string(&listen_file).unwrap().trim().to_owned();

    // 1. MCP initialize 握手
    let init = mcp_rpc(
        &mcp_addr,
        1,
        "initialize",
        json!({ "clientInfo": { "name": "test-mcp-client", "version": "1.0" } }),
    )
    .await;
    assert_eq!(init["result"]["protocolVersion"], "2024-11-05");
    let (status, body) = mcp_post(
        &mcp_addr,
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert!(body.is_empty());

    // 2. 等待 Rust + Python 两个工具都注册到位
    let mut tools = Vec::new();
    let tool_deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < tool_deadline {
        let resp = mcp_rpc(&mcp_addr, 2, "tools/list", json!({})).await;
        tools = resp["result"]["tools"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if tools.iter().any(|t| t["name"] == "rust_sum")
            && tools.iter().any(|t| t["name"] == "py_format")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        tools.iter().any(|t| t["name"] == "rust_sum"),
        "缺少 Rust 工具：{tools:?}"
    );
    assert!(
        tools.iter().any(|t| t["name"] == "py_format"),
        "缺少 Python 工具：{tools:?}"
    );

    // 3. 调用 Rust 工具与 Python 工具 v1
    let rust_call = mcp_rpc(
        &mcp_addr,
        3,
        "tools/call",
        json!({ "name": "rust_sum", "arguments": { "a": 19, "b": 23 } }),
    )
    .await;
    let rust_text = rust_call["result"]["content"][0]["text"].as_str().unwrap();
    let rust_json: Value = serde_json::from_str(rust_text).unwrap();
    assert_eq!(rust_json["sum"], 42);
    assert_eq!(rust_json["provider"], "rust-native");

    let py_v1_call = mcp_rpc(
        &mcp_addr,
        4,
        "tools/call",
        json!({ "name": "py_format", "arguments": { "text": "cordis" } }),
    )
    .await;
    let py_v1_json: Value =
        serde_json::from_str(py_v1_call["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(py_v1_json["formatted"], "v1:cordis");
    assert_eq!(py_v1_json["version"], "0.1.0");

    // 4. 运行中将 Python 工具热替换为 v2（不重启 MCP Server，也不重启 MCP 客户端）
    fs::write(&swap_trigger, "go\n").unwrap();
    let swap_deadline = Instant::now() + Duration::from_secs(30);
    while !swap_done.is_file() {
        assert!(
            Instant::now() < swap_deadline,
            "等待 Python 工具热替换完成超时"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let swap_outcome: Value = serde_json::from_slice(&fs::read(&swap_done).unwrap()).unwrap();
    assert_eq!(
        swap_outcome["state"], "succeeded",
        "热替换失败：{swap_outcome}"
    );

    // 5. 原 MCP 客户端直接再次调用 py_format -> 立即获得 v2 结果！
    let mut got_v2 = false;
    let v2_deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < v2_deadline {
        let py_v2_call = mcp_rpc(
            &mcp_addr,
            5,
            "tools/call",
            json!({ "name": "py_format", "arguments": { "text": "cordis" } }),
        )
        .await;
        if let Some(text) = py_v2_call["result"]["content"][0]["text"].as_str()
            && let Ok(parsed) = serde_json::from_str::<Value>(text)
            && parsed["formatted"] == "v2:cordis"
            && parsed["version"] == "0.2.0"
        {
            got_v2 = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(got_v2, "热替换后 MCP 客户端未观测到 py_format v2");

    drop(running);
    case.success();
}
