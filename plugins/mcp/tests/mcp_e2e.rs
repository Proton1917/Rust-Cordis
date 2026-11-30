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
    mcp_post_body(addr, serde_json::to_vec(&message).unwrap()).await
}

async fn mcp_post_body(addr: &str, body: Vec<u8>) -> (StatusCode, Bytes) {
    let stream = TcpStream::connect(addr).await.expect("连接 MCP HTTP 服务");
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("HTTP 握手");
    let driver = tokio::spawn(async move {
        let _ = conn.await;
    });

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

fn write_py_tool(
    dir: &Path,
    python_exe: &str,
    sdk_dir: &Path,
    version: &str,
    tag: &str,
    work: &Path,
) {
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
        r#"import asyncio, json, os, pathlib, sys
sys.path.insert(0, {sdk})
from cordis_sdk import Component, CordisError, run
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
            if "operation_id" in parsed:
                directory = pathlib.Path({work})
                with (directory / "writes.jsonl").open("a", encoding="utf-8") as journal:
                    journal.write(json.dumps([parsed["operation_id"], "{tag}"]) + "\n")
                    journal.flush()
                    os.fsync(journal.fileno())
                if "{tag}" == "v1":
                    (directory / "write-committed").touch()
                    await asyncio.Event().wait()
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
    bad_handler = ctx.service("cordis.mcp-tool@1.0", object(), ToolBinding)
    try:
        await mcp.invoke("cordis.mcp@1.0", "register_tool",
                         [{{**spec, "input_schema_json": "invalid json"}}, bad_handler])
    except CordisError as err:
        if err.code != 2:
            raise
    else:
        raise RuntimeError("无效的参数声明覆盖了已登记的工具")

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
        work = serde_json::to_string(work).unwrap(),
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
        &work,
    );
    let py_v2_dir = work.join("py-tool-v2");
    write_py_tool(&py_v2_dir, &python_exe, &sdk_dir, "0.2.0", "v2", &work);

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
    assert_ne!(init["result"]["capabilities"]["tools"]["listChanged"], true);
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

    // 直接发出原始请求字节，保留小数和指数写法以及超出 f64 精确范围的数位。
    #[derive(serde::Deserialize)]
    struct SumCase {
        id: u64,
        request: String,
        sum: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct SumReply {
        sum: i128,
        provider: String,
    }
    let cases: Vec<SumCase> = serde_json::from_str(include_str!("sum-cases.json")).unwrap();
    let mut observed = Vec::new();
    for case in cases {
        let (status, bytes) = mcp_post_body(&mcp_addr, case.request.into_bytes()).await;
        assert_eq!(status, StatusCode::OK);
        let reply: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reply["id"], case.id);
        let result = &reply["result"];
        let text = result["content"][0]["text"].as_str().unwrap();
        let actual = match result["isError"].as_bool().unwrap() {
            true => {
                assert!(text.ends_with("(code 2)"), "{reply}");
                None
            }
            false => {
                let output: SumReply = serde_json::from_str(text).unwrap();
                assert_eq!(output.provider, "rust-native");
                Some(output.sum.to_string())
            }
        };
        assert_eq!(actual, case.sum, "请求 {}", case.id);
        observed.push(json!({"id": case.id, "sum": actual}));
    }
    println!("CORDIS_MCP_SUM\t{}", json!(observed));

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

    // 旧提供方持久写入后挂起应答，再由管理服务执行换代。
    let addr = mcp_addr.clone();
    let order =
        json!({"name": "py_format", "arguments": {"operation_id": "order-1", "text": "before"}});
    let first_attempt = order.clone();
    let pending_call =
        tokio::spawn(async move { mcp_rpc(&addr, 6, "tools/call", first_attempt).await });
    tokio::time::timeout(Duration::from_secs(10), async {
        while !work.join("write-committed").exists() {
            assert!(!pending_call.is_finished(), "旧请求在写入确认前结束");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("等待旧工具确认写盘");
    assert!(!pending_call.is_finished(), "换代前旧请求应在途");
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

    let retired = tokio::time::timeout(Duration::from_secs(5), pending_call)
        .await
        .expect("提供方退役后在途调用应结束")
        .unwrap();
    let next = mcp_rpc(
        &mcp_addr,
        7,
        "tools/call",
        json!({
            "name": "py_format", "arguments": {"operation_id": "order-2", "text": "cordis"}
        }),
    )
    .await;
    let read_journal = || -> Vec<Value> {
        fs::read_to_string(work.join("writes.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    };
    let journal = read_journal();
    // 新的 JSON-RPC 请求携带原工具参数，观察业务操作在两代提供方中的执行次数。
    let retry = mcp_rpc(&mcp_addr, 8, "tools/call", order.clone()).await;
    let after_retry = read_journal();
    let evidence = json!({
        "old_call": retired, "new_call": next, "writes": journal, "replacement": swap_outcome["state"],
        "client_retry": {"original_and_retry_params": order, "response": retry, "writes_after": after_retry}
    });
    fs::write(
        work.join("inflight-result.json"),
        serde_json::to_vec_pretty(&evidence).unwrap(),
    )
    .unwrap();
    assert_eq!(retired["id"], 6);
    assert_eq!(retired["result"]["isError"], true, "{retired}");
    let reason = retired["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        reason.contains("code 4"),
        "旧调用应收到提供方退役错误：{reason}"
    );
    assert_eq!(next["id"], 7);
    assert_eq!(next["result"]["isError"], false, "{next}");
    let result: Value =
        serde_json::from_str(next["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        result,
        json!({"formatted": "v2:cordis", "version": "0.2.0"})
    );
    assert_eq!(
        journal,
        [json!(["order-1", "v1"]), json!(["order-2", "v2"])]
    );
    assert_eq!(retry["id"], 8);
    assert_eq!(retry["result"]["isError"], false, "{retry}");
    let retried: Value =
        serde_json::from_str(retry["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        retried,
        json!({"formatted": "v2:before", "version": "0.2.0"})
    );
    assert_eq!(
        after_retry,
        [
            json!(["order-1", "v1"]),
            json!(["order-2", "v2"]),
            json!(["order-1", "v2"])
        ]
    );

    println!("CORDIS_MCP_REPLACEMENT\t{evidence}");
    drop(running);
    case.success();
}
