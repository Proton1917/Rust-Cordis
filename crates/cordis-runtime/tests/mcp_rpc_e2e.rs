//! 端到端验证 `cordis.mcp@1.0` UP/1 服务 RPC：
//! 经真实 `cordis` + `cordis-host` + `cordis-mcp` cdylib 与两个独立 Python UP/1 实例，
//! 直接验证 register_tool / list_tools / call_tool / unregister_tool 所有权边界。

use cordis_testkit::cleanup::TestGuard;
use cordis_testkit::e2e::{
    Core, build, exe_name, lib_name, python_executable, send_op, wait_active,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn build_artifacts(root: &Path, guard: &TestGuard) -> PathBuf {
    build(
        root,
        guard,
        "mcp-rpc-e2e-bins",
        &["cordis-mcp"],
        &[&lib_name("cordis_mcp")],
    )
}

fn write_mcp_peer_plugin(dir: &Path, python_exe: &str, sdk_dir: &Path, work: &Path) {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("cordis-plugin.toml"),
        format!(
            "name = \"mcp-peer\"\nversion = \"0.1.0\"\nsocket = \"process\"\nprotocol = 1\ncommand = [{}, \"-u\", \"main.py\"]\n",
            serde_json::to_string(python_exe).unwrap()
        ),
    )
    .unwrap();
    let script = format!(
        r#"import asyncio, json, pathlib, sys
sys.path.insert(0, {sdk})
from cordis_sdk import Component, CordisError, run
import cordis_sdk.wit as wit

WORK = pathlib.Path({work})

class EchoTool:
    def __init__(self, owner, tool_name):
        self.owner = owner
        self.tool_name = tool_name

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
            return {{
                "content_json": json.dumps({{
                    "owner": provider.owner,
                    "tool": provider.tool_name,
                    "input": parsed.get("input", ""),
                }}),
                "is_error": False,
            }}
        raise CordisError(3, f"unknown method {{method}}")

async def handle_command(ctx, mcp, label, req):
    op = req["op"]
    if op == "register_tool":
        spec = {{
            "name": req["name"],
            "description": req["description"],
            "input_schema_json": json.dumps(req["schema"]),
        }}
        handler = ctx.service(
            "cordis.mcp-tool@1.0",
            EchoTool(label, req["name"]),
            ToolBinding,
        )
        return await mcp.invoke("cordis.mcp@1.0", "register_tool", [spec, handler])
    if op == "list_tools":
        return await mcp.invoke("cordis.mcp@1.0", "list_tools", [])
    if op == "call_tool":
        return await mcp.invoke(
            "cordis.mcp@1.0",
            "call_tool",
            [req["name"], json.dumps(req["arguments"])],
        )
    if op == "unregister_tool":
        return await mcp.invoke("cordis.mcp@1.0", "unregister_tool", [req["id"]])
    raise RuntimeError(f"unknown op: {{op}}")

async def command_loop(ctx, label):
    cmd_dir = WORK / "cmd" / label
    res_dir = WORK / "res" / label
    cmd_dir.mkdir(parents=True, exist_ok=True)
    res_dir.mkdir(parents=True, exist_ok=True)
    mcp = await ctx.get("cordis.mcp@1.0", wit)
    try:
        while True:
            files = sorted(p for p in cmd_dir.iterdir() if p.suffix == ".json")
            for path in files:
                out_path = res_dir / path.name
                if out_path.exists():
                    continue
                req = json.loads(path.read_text(encoding="utf-8"))
                try:
                    val = await handle_command(ctx, mcp, label, req)
                    reply = {{"ok": True, "value": val}}
                except CordisError as err:
                    reply = {{"ok": False, "code": err.code, "message": err.message}}
                except Exception as exc:
                    reply = {{"ok": False, "code": -1, "message": repr(exc)}}
                tmp = out_path.with_suffix(".tmp")
                tmp.write_text(json.dumps(reply, ensure_ascii=False), encoding="utf-8")
                tmp.replace(out_path)
            await asyncio.sleep(0.01)
    finally:
        mcp.close()

async def apply(ctx, config):
    label = str((config or {{}}).get("label", "owner"))
    await ctx.task(lambda: command_loop(ctx, label), f"mcp-peer-{{label}}")

run(
    "mcp-peer",
    [Component(name="peer", inject={{"cordis.mcp@1.0": True}}, apply=apply)],
    version="0.1.0",
)
"#,
        sdk = serde_json::to_string(&sdk_dir.to_string_lossy().into_owned()).unwrap(),
        work = serde_json::to_string(&work.to_string_lossy().into_owned()).unwrap(),
    );
    fs::write(dir.join("main.py"), script).unwrap();
}

#[test]
fn mcp_service_rpc_lists_calls_and_enforces_unregister_ownership() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let case = TestGuard::for_package(Path::new(env!("CARGO_MANIFEST_DIR")), "mcp-rpc-e2e");
    let work = case.directory("mcp-rpc-e2e");
    fs::create_dir_all(work.join("plugins")).unwrap();

    let bins = build_artifacts(&root, &case);
    let python_exe = python_executable();
    let sdk_dir = root.join("sdks/python").canonicalize().unwrap();

    let mcp_lib = lib_name("cordis_mcp");
    fs::copy(bins.join(&mcp_lib), work.join("plugins").join(&mcp_lib)).unwrap();
    write_mcp_peer_plugin(&work.join("plugins/mcp-peer"), &python_exe, &sdk_dir, &work);

    let listen_file = work.join("mcp-listen.txt");
    let cordis_toml = format!(
        "format_version = 2\n\
         requires_core = \">=0.1.10,<0.2.0\"\n\n\
         [runtime]\n\
         plugin_dir = \".cordis/plugins\"\n\
         source_dirs = [\"plugins\"]\n\
         state_dir = \"state\"\n\
         checkpoint_ms = 0\n\
         invoke_timeout_ms = 30000\n\n\
         [instance.mcp]\n\
         plugin = {mcp}\n\
         component = \"mcp-server\"\n\
         config = {{ listen = \"127.0.0.1:0\", listen_file = {lf} }}\n\n\
         [instance.owner-a]\n\
         plugin = \"mcp-peer\"\n\
         component = \"peer\"\n\
         config = {{ label = \"owner-a\" }}\n\n\
         [instance.owner-b]\n\
         plugin = \"mcp-peer\"\n\
         component = \"peer\"\n\
         config = {{ label = \"owner-b\" }}\n",
        mcp = serde_json::to_string(&mcp_lib).unwrap(),
        lf = serde_json::to_string(&listen_file.to_string_lossy().into_owned()).unwrap(),
    );
    fs::write(work.join("cordis.toml"), cordis_toml).unwrap();

    let core_bin = bins.join(exe_name("cordis"));
    let mut running = Core::spawn(&core_bin, &work, "core");
    wait_active(&work, "mcp");
    wait_active(&work, "owner-a");
    wait_active(&work, "owner-b");

    let mut seq_a = 1u64;
    let mut seq_b = 1u64;
    let mut next_a = || {
        let id = seq_a;
        seq_a += 1;
        id
    };
    let mut next_b = || {
        let id = seq_b;
        seq_b += 1;
        id
    };

    // 1. owner-a 注册 tool_a，owner-b 注册 tool_b
    let schema_a = json!({
        "type": "object",
        "properties": { "input": { "type": "string" } },
        "required": ["input"]
    });
    let schema_b = json!({
        "type": "object",
        "properties": { "input": { "type": "string" } },
        "required": ["input"]
    });
    let reg_a = send_op(
        &work,
        "owner-a",
        next_a(),
        json!({
            "op": "register_tool",
            "name": "tool_a",
            "description": "Tool owned by owner-a",
            "schema": schema_a
        }),
    );
    assert_eq!(reg_a["ok"], true, "owner-a 注册 tool_a 失败：{reg_a}");
    let tool_a_id = reg_a["value"].as_u64().expect("tool_a_id 应为 u64");

    let reg_b = send_op(
        &work,
        "owner-b",
        next_b(),
        json!({
            "op": "register_tool",
            "name": "tool_b",
            "description": "Tool owned by owner-b",
            "schema": schema_b
        }),
    );
    assert_eq!(reg_b["ok"], true, "owner-b 注册 tool_b 失败：{reg_b}");
    let _tool_b_id = reg_b["value"].as_u64().expect("tool_b_id 应为 u64");

    // 2. owner-b 直接经 cordis.mcp@1.0::list_tools 看到两个工具及其精确 schema
    let listed = send_op(&work, "owner-b", next_b(), json!({ "op": "list_tools" }));
    assert_eq!(listed["ok"], true, "list_tools 失败：{listed}");
    let tools = listed["value"].as_array().unwrap();
    let spec_a = tools
        .iter()
        .find(|t| t["name"] == "tool_a")
        .expect("list_tools 缺少 tool_a");
    let spec_b = tools
        .iter()
        .find(|t| t["name"] == "tool_b")
        .expect("list_tools 缺少 tool_b");
    assert_eq!(spec_a["description"], "Tool owned by owner-a");
    assert_eq!(spec_b["description"], "Tool owned by owner-b");
    assert_eq!(
        serde_json::from_str::<Value>(spec_a["input_schema_json"].as_str().unwrap()).unwrap(),
        schema_a
    );
    assert_eq!(
        serde_json::from_str::<Value>(spec_b["input_schema_json"].as_str().unwrap()).unwrap(),
        schema_b
    );

    // 3. owner-b 直接经 cordis.mcp@1.0::call_tool("tool_a", ...) 收到 owner-a 的真实执行结果
    let call_a = send_op(
        &work,
        "owner-b",
        next_b(),
        json!({
            "op": "call_tool",
            "name": "tool_a",
            "arguments": { "input": "hello-from-b" }
        }),
    );
    assert_eq!(call_a["ok"], true, "call_tool(tool_a) 失败：{call_a}");
    assert_eq!(call_a["value"]["is_error"], false, "{call_a}");
    let payload_a: Value =
        serde_json::from_str(call_a["value"]["content_json"].as_str().unwrap()).unwrap();
    assert_eq!(
        payload_a,
        json!({ "owner": "owner-a", "tool": "tool_a", "input": "hello-from-b" })
    );

    // 4. owner-b 尝试注销 owner-a 的 tool_a_id：不得移除 tool_a，且 tool_a 仍可见且可调用
    let cross_unreg = send_op(
        &work,
        "owner-b",
        next_b(),
        json!({ "op": "unregister_tool", "id": tool_a_id }),
    );
    // ScopedMcp::unregister_tool 仅允许删除所属 scoped 视图的句柄（跨视图调用或返回错误，或静默忽略不删表项）
    assert!(
        cross_unreg["ok"] == false || cross_unreg["value"].is_null(),
        "意外的跨视图 unregister_tool 返回：{cross_unreg}"
    );

    let listed_after_cross = send_op(&work, "owner-b", next_b(), json!({ "op": "list_tools" }));
    assert_eq!(listed_after_cross["ok"], true);
    let names_after_cross: Vec<&str> = listed_after_cross["value"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(
        names_after_cross.contains(&"tool_a") && names_after_cross.contains(&"tool_b"),
        "跨视图 unregister_tool 不得移除 tool_a：{names_after_cross:?}"
    );

    let call_a_still = send_op(
        &work,
        "owner-b",
        next_b(),
        json!({
            "op": "call_tool",
            "name": "tool_a",
            "arguments": { "input": "still-alive" }
        }),
    );
    assert_eq!(
        call_a_still["ok"], true,
        "跨视图注销后 tool_a 必须仍可调用：{call_a_still}"
    );
    let payload_still: Value =
        serde_json::from_str(call_a_still["value"]["content_json"].as_str().unwrap()).unwrap();
    assert_eq!(
        payload_still,
        json!({ "owner": "owner-a", "tool": "tool_a", "input": "still-alive" })
    );

    // 5. owner-a 注销自有 tool_a_id：tool_a 消失且调用失败，tool_b 保持可见且可调用
    let owner_unreg = send_op(
        &work,
        "owner-a",
        next_a(),
        json!({ "op": "unregister_tool", "id": tool_a_id }),
    );
    assert_eq!(
        owner_unreg["ok"], true,
        "owner-a 注销 tool_a 失败：{owner_unreg}"
    );

    let listed_final = send_op(&work, "owner-b", next_b(), json!({ "op": "list_tools" }));
    assert_eq!(listed_final["ok"], true);
    let names_final: Vec<&str> = listed_final["value"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(
        !names_final.contains(&"tool_a"),
        "owner-a 注销后 tool_a 必须从 list_tools 消失：{names_final:?}"
    );
    assert!(
        names_final.contains(&"tool_b"),
        "tool_b 必须保持可见：{names_final:?}"
    );

    let call_a_gone = send_op(
        &work,
        "owner-b",
        next_b(),
        json!({
            "op": "call_tool",
            "name": "tool_a",
            "arguments": { "input": "after-unreg" }
        }),
    );
    assert_eq!(
        call_a_gone["ok"], false,
        "已注销工具 tool_a 调用必须失败：{call_a_gone}"
    );
    assert_eq!(
        call_a_gone["code"], 3,
        "工具缺席应返回错误码 3：{call_a_gone}"
    );

    let call_b_ok = send_op(
        &work,
        "owner-a",
        next_a(),
        json!({
            "op": "call_tool",
            "name": "tool_b",
            "arguments": { "input": "ping-b" }
        }),
    );
    assert_eq!(call_b_ok["ok"], true, "tool_b 应保持可调用：{call_b_ok}");
    let payload_b: Value =
        serde_json::from_str(call_b_ok["value"]["content_json"].as_str().unwrap()).unwrap();
    assert_eq!(
        payload_b,
        json!({ "owner": "owner-b", "tool": "tool_b", "input": "ping-b" })
    );

    running.terminate();
    case.success();
}
