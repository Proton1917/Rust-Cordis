//! 端到端验证遗留管理接口 `cordis.manage@1.1`：
//! 经真实 `cordis` 核心，验证：
//! - 仅授予 `cordis.manage@2` 的实例无法解析 `cordis.manage@1.1`；
//! - 授予 `cordis.manage@1` 的控制实例经 `cordis.manage@1.1` 执行 install、
//!   失败候选 replace_batch 回滚与 1.x 结果映射、有效 v2 replace_batch 原子提交，以及 shutdown 优雅退出（退出码 0）。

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
                "等待 shutdown 退出超时，日志目录：{}",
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
            "--target-dir",
        ])
        .arg(&target_dir)
        .output()
        .expect("构建 manage legacy E2E 产物");
    assert!(
        output.status.success(),
        "构建失败：\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    cordis_testkit::build::snapshot_artifacts(
        guard,
        "manage-legacy-e2e-bins",
        "debug",
        &["cordis", "cordis-host"],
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

fn write_worker_plugin(
    dir: &Path,
    python_exe: &str,
    sdk_dir: &Path,
    version: &str,
    tag: &str,
    fail_apply: bool,
    cleanup_marker: Option<&Path>,
) {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("cordis-plugin.toml"),
        format!(
            "name = \"worker-py\"\nversion = \"{version}\"\nsocket = \"process\"\nprotocol = 1\ncommand = [{}, \"-u\", \"main.py\"]\n",
            serde_json::to_string(python_exe).unwrap()
        ),
    )
    .unwrap();
    let marker_expr = match cleanup_marker {
        Some(path) => serde_json::to_string(&path.to_string_lossy().into_owned()).unwrap(),
        None => "None".to_owned(),
    };
    let script = format!(
        r#"import pathlib, sys
sys.path.insert(0, {sdk})
from cordis_sdk import Component, CordisError, run
import cordis_sdk.wit as wit

FAIL_APPLY = {fail_apply}
CLEANUP_MARKER = {marker}

class WorkerBinding:
    Tagged = wit.Tagged
    SCHEMA = {{
        "services": [{{
            "interface": "demo.worker@1.0",
            "class": "Worker",
            "methods": [{{"name": "version"}}],
        }}]
    }}

    @staticmethod
    async def dispatch(provider, transport, interface, method, args):
        if method == "version":
            return "{tag}"
        raise CordisError(3, f"unknown method {{method}}")

async def apply(ctx, config):
    if FAIL_APPLY:
        raise CordisError(1, "simulated bad candidate apply failure")
    await ctx.provide("demo.worker@1.0", object(), WorkerBinding)
    if CLEANUP_MARKER is not None:
        async def body(scope):
            async def cleanup(_c):
                pathlib.Path(CLEANUP_MARKER).write_text("{tag}-cleaned\n", encoding="utf-8")
            await scope.defer(cleanup)
        await ctx.effect(body, "worker-cleanup-marker")

run(
    "worker-py",
    [Component(name="worker", provides=("demo.worker@1.0",), apply=apply)],
    version="{version}",
)
"#,
        sdk = serde_json::to_string(&sdk_dir.to_string_lossy().into_owned()).unwrap(),
        fail_apply = if fail_apply { "True" } else { "False" },
        marker = marker_expr,
    );
    fs::write(dir.join("main.py"), script).unwrap();
}

fn write_controller_plugin(dir: &Path, python_exe: &str, sdk_dir: &Path, work: &Path) {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("cordis-plugin.toml"),
        format!(
            "name = \"manage-driver\"\nversion = \"0.1.0\"\nsocket = \"process\"\nprotocol = 1\ncommand = [{}, \"-u\", \"main.py\"]\n",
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

async def handle_command(ctx, req):
    op = req["op"]
    if op == "probe_legacy_manage":
        try:
            legacy = await ctx.get("cordis.manage@1.1", wit)
            legacy.close()
            return {{"resolved": True}}
        except CordisError as err:
            return {{"resolved": False, "code": err.code, "message": err.message}}
    if op == "probe_v2_manage":
        v2 = await ctx.get("cordis.manage@2.0", wit)
        v2.close()
        return {{"resolved": True}}
    if op == "call_worker":
        worker = await ctx.get("demo.worker@1.0", wit)
        try:
            return await worker.invoke("demo.worker@1.0", "version", [])
        finally:
            worker.close()
    if op == "legacy_invoke":
        manage = await ctx.get("cordis.manage@1.1", wit)
        try:
            return await manage.invoke("cordis.manage@1.1", req["method"], req.get("args", []))
        finally:
            manage.close()
    if op == "runtime_snapshot":
        runtime = await ctx.get("cordis.runtime@1.5", wit)
        try:
            return await runtime.invoke("cordis.runtime@1.5", "snapshot", [])
        finally:
            runtime.close()
    raise RuntimeError(f"unknown op: {{op}}")

async def command_loop(ctx, label):
    cmd_dir = WORK / "cmd" / label
    res_dir = WORK / "res" / label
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
    label = str((config or {{}}).get("label", "driver"))
    await ctx.task(lambda: command_loop(ctx, label), f"manage-driver-{{label}}")

run(
    "manage-driver",
    [
        Component(
            name="legacy-controller",
            inject={{"cordis.manage@1.1": True, "cordis.runtime@1.5": True, "demo.worker@1.0": False}},
            apply=apply,
        ),
        Component(
            name="v2-only-observer",
            inject={{"cordis.manage@2.0": True, "cordis.manage@1.1": False}},
            apply=apply,
        ),
    ],
    version="0.1.0",
)
"#,
        sdk = serde_json::to_string(&sdk_dir.to_string_lossy().into_owned()).unwrap(),
        work = serde_json::to_string(&work.to_string_lossy().into_owned()).unwrap(),
    );
    fs::write(dir.join("main.py"), script).unwrap();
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

#[test]
fn manage_v1_1_legacy_enforces_grants_install_replace_batch_and_shutdown() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let case = TestGuard::for_package(Path::new(env!("CARGO_MANIFEST_DIR")), "manage-legacy-e2e");
    let work = case.directory("manage-legacy-e2e");
    fs::create_dir_all(work.join("plugins")).unwrap();

    let bins = build_artifacts(&root, &case);
    let python_exe = resolve_python();
    let sdk_dir = root.join("sdks/python").canonicalize().unwrap();

    let v2_cleanup_marker = work.join("worker-v2-cleaned.txt");
    write_worker_plugin(
        &work.join("plugins/worker-py"),
        &python_exe,
        &sdk_dir,
        "0.1.0",
        "v1",
        false,
        None,
    );
    let bad_dir = work.join("candidate-bad");
    write_worker_plugin(&bad_dir, &python_exe, &sdk_dir, "0.1.5", "bad", true, None);
    let v2_dir = work.join("candidate-v2");
    write_worker_plugin(
        &v2_dir,
        &python_exe,
        &sdk_dir,
        "0.2.0",
        "v2",
        false,
        Some(&v2_cleanup_marker),
    );
    write_controller_plugin(
        &work.join("plugins/manage-driver"),
        &python_exe,
        &sdk_dir,
        &work,
    );

    let cordis_toml = "\
format_version = 2
requires_core = \">=0.1.10,<0.2.0\"

[runtime]
plugin_dir = \".cordis/plugins\"
source_dirs = [\"plugins\"]
state_dir = \"state\"
checkpoint_ms = 0
confirm_ms = 0
invoke_timeout_ms = 30000
lifecycle_timeout_ms = 15000

[instance.worker]
plugin = \"worker-py\"
component = \"worker\"

[instance.legacy-admin]
plugin = \"manage-driver\"
component = \"legacy-controller\"
config = { label = \"legacy-admin\" }
grants = { \"cordis.manage@1\" = [\"install\", \"replace_batch\", \"shutdown\"] }

[instance.non-legacy]
plugin = \"manage-driver\"
component = \"v2-only-observer\"
config = { label = \"non-legacy\" }
grants = { \"cordis.manage@2\" = [\"install\", \"replace_batch\", \"shutdown\"] }
";
    fs::write(work.join("cordis.toml"), cordis_toml).unwrap();

    let core_bin = bins.join(exe_name("cordis"));
    let mut running = Running::spawn(&core_bin, &work);
    wait_active(&work, "worker");
    wait_active(&work, "legacy-admin");
    wait_active(&work, "non-legacy");

    let mut seq_admin = 1u64;
    let mut seq_non_legacy = 1u64;
    let mut next_admin = || {
        let id = seq_admin;
        seq_admin += 1;
        id
    };
    let mut next_non_legacy = || {
        let id = seq_non_legacy;
        seq_non_legacy += 1;
        id
    };

    // 1. 验证仅授予 cordis.manage@2 的 non-legacy 实例可以解析 v2 但无法解析 cordis.manage@1.1
    let probe_v2 = send_op(
        &work,
        "non-legacy",
        next_non_legacy(),
        json!({ "op": "probe_v2_manage" }),
    );
    assert_eq!(probe_v2["ok"], true);
    assert_eq!(probe_v2["value"]["resolved"], true, "{probe_v2}");

    let probe_legacy = send_op(
        &work,
        "non-legacy",
        next_non_legacy(),
        json!({ "op": "probe_legacy_manage" }),
    );
    assert_eq!(probe_legacy["ok"], true, "探测执行异常：{probe_legacy}");
    assert_eq!(
        probe_legacy["value"]["resolved"], false,
        "仅授予 v2 的实例不得解析 cordis.manage@1.1：{probe_legacy}"
    );
    assert_eq!(
        probe_legacy["value"]["code"], 4,
        "缺失 cordis.manage@1.1 应返回视图缺席错误码 4：{probe_legacy}"
    );
    assert!(
        probe_legacy["value"]["message"]
            .as_str()
            .is_some_and(|msg| msg.contains("absent")),
        "应明确报告 cordis.manage@1 在提交视图中缺席：{probe_legacy}"
    );

    // 验证遗留接口拒绝未授权/v2 专属方法
    let denied_v2_method = send_op(
        &work,
        "legacy-admin",
        next_admin(),
        json!({
            "op": "legacy_invoke",
            "method": "result",
            "args": ["req-unknown"]
        }),
    );
    assert_eq!(
        denied_v2_method["ok"], false,
        "cordis.manage@1.1 不得开放 v2 专属 result 方法：{denied_v2_method}"
    );

    // 确认 worker 当前版本为 v1
    let v1_check = send_op(
        &work,
        "legacy-admin",
        next_admin(),
        json!({ "op": "call_worker" }),
    );
    assert_eq!(v1_check["ok"], true);
    assert_eq!(v1_check["value"], "v1", "{v1_check}");

    // 2. install(bad_dir) 与 install(v2_dir) 返回固定安装引用
    let install_bad = send_op(
        &work,
        "legacy-admin",
        next_admin(),
        json!({
            "op": "legacy_invoke",
            "method": "install",
            "args": [bad_dir.to_string_lossy().into_owned()]
        }),
    );
    assert_eq!(install_bad["ok"], true, "安装 bad 候选失败：{install_bad}");
    let bad_ref = install_bad["value"].as_str().unwrap().to_owned();
    assert!(!bad_ref.is_empty(), "install 应返回非空固定程序引用");

    let install_v2 = send_op(
        &work,
        "legacy-admin",
        next_admin(),
        json!({
            "op": "legacy_invoke",
            "method": "install",
            "args": [v2_dir.to_string_lossy().into_owned()]
        }),
    );
    assert_eq!(install_v2["ok"], true, "安装 v2 候选失败：{install_v2}");
    let v2_ref = install_v2["value"].as_str().unwrap().to_owned();
    assert!(
        !v2_ref.is_empty() && v2_ref != bad_ref,
        "v2 引用异常：{v2_ref}"
    );

    // 3. replace_batch([["worker", bad_ref]], false, req_rollback)：回滚并映射为 1.x rejected 终态，worker 保持 v1
    let req_rollback = "legacy-req-rollback";
    let bad_ticket = send_op(
        &work,
        "legacy-admin",
        next_admin(),
        json!({
            "op": "legacy_invoke",
            "method": "replace_batch",
            "args": [[["worker", bad_ref]], false, req_rollback]
        }),
    );
    assert_eq!(bad_ticket["ok"], true, "提交回滚批次失败：{bad_ticket}");
    assert_eq!(bad_ticket["value"]["id"], req_rollback, "{bad_ticket}");

    // 内部状态快照应记录 restored（回滚完成）或 rejected
    let raw_rollback = until(
        "等待回滚批次终态写入 status.json",
        Duration::from_secs(20),
        || {
            let snap = read_status(&work)?;
            snap["last_batch"]
                .as_array()?
                .iter()
                .find(|row| {
                    row["caller"] == "legacy-admin"
                        && row["id"] == req_rollback
                        && row["state"] != "pending"
                })
                .cloned()
        },
    );
    assert!(
        matches!(
            raw_rollback["state"].as_str(),
            Some("restored" | "rejected")
        ),
        "坏候选批次应回滚或拒绝：{raw_rollback}"
    );

    // 1.x 运行快照接口 cordis.runtime@1.5::snapshot() 必须把 restored 映射为 1.x 格式 "rejected"
    let snap_1x = send_op(
        &work,
        "legacy-admin",
        next_admin(),
        json!({ "op": "runtime_snapshot" }),
    );
    assert_eq!(
        snap_1x["ok"], true,
        "读取 cordis.runtime@1.5 快照失败：{snap_1x}"
    );
    let mapped_rollback = snap_1x["value"]["last_batch"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["caller"] == "legacy-admin" && row["id"] == req_rollback)
        .expect("1.x 运行快照缺少回滚批次记录");
    assert_eq!(
        mapped_rollback["state"], "rejected",
        "1.x 快照必须把回滚终态映射为 rejected：{mapped_rollback}"
    );

    // worker 仍由 v1 提供服务
    let still_v1 = send_op(
        &work,
        "legacy-admin",
        next_admin(),
        json!({ "op": "call_worker" }),
    );
    assert_eq!(still_v1["ok"], true);
    assert_eq!(
        still_v1["value"], "v1",
        "回滚后 worker 必须保持 v1：{still_v1}"
    );

    // 4. replace_batch([["worker", v2_ref]], false, req_commit)：原子提交并由 v2 提供服务
    let req_commit = "legacy-req-commit";
    let v2_ticket = send_op(
        &work,
        "legacy-admin",
        next_admin(),
        json!({
            "op": "legacy_invoke",
            "method": "replace_batch",
            "args": [[["worker", v2_ref]], false, req_commit]
        }),
    );
    assert_eq!(v2_ticket["ok"], true, "提交 v2 批次失败：{v2_ticket}");
    assert_eq!(v2_ticket["value"]["id"], req_commit, "{v2_ticket}");

    let raw_commit = until(
        "等待 v2 批次提交完成",
        Duration::from_secs(20),
        || {
            let snap = read_status(&work)?;
            snap["last_batch"]
                .as_array()?
                .iter()
                .find(|row| {
                    row["caller"] == "legacy-admin"
                        && row["id"] == req_commit
                        && row["state"] != "pending"
                })
                .cloned()
        },
    );
    assert!(
        matches!(
            raw_commit["state"].as_str(),
            Some("succeeded" | "committed_with_cleanup")
        ),
        "v2 批次提交失败：{raw_commit}"
    );

    let snap_1x_commit = send_op(
        &work,
        "legacy-admin",
        next_admin(),
        json!({ "op": "runtime_snapshot" }),
    );
    assert_eq!(snap_1x_commit["ok"], true);
    let mapped_commit = snap_1x_commit["value"]["last_batch"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["caller"] == "legacy-admin" && row["id"] == req_commit)
        .expect("1.x 快照缺少提交批次记录");
    assert_eq!(
        mapped_commit["state"], "succeeded",
        "1.x 快照应将成功批次映射为 succeeded：{mapped_commit}"
    );

    let now_v2 = send_op(
        &work,
        "legacy-admin",
        next_admin(),
        json!({ "op": "call_worker" }),
    );
    assert_eq!(now_v2["ok"], true);
    assert_eq!(now_v2["value"], "v2", "提交后 worker 应切换为 v2：{now_v2}");

    // 5. shutdown()：1.1 返回 null，核心执行资源清理并以退出码 0 结束
    let shutdown_reply = send_op(
        &work,
        "legacy-admin",
        next_admin(),
        json!({
            "op": "legacy_invoke",
            "method": "shutdown",
            "args": []
        }),
    );
    assert_eq!(
        shutdown_reply["ok"], true,
        "legacy shutdown 调用失败：{shutdown_reply}"
    );
    assert!(
        shutdown_reply["value"].is_null(),
        "cordis.manage@1.1::shutdown 应返回 null：{shutdown_reply}"
    );

    running.wait_exit_zero(&work);
    assert!(
        v2_cleanup_marker.is_file(),
        "shutdown 前应执行 worker v2 效应清理回调"
    );
    let final_status = read_status(&work).expect("停机后应写出最终 status.json");
    assert_eq!(final_status["phase"], "stopped", "{final_status}");

    println!(
        "CORDIS_WITNESS\t{}",
        json!({
            "witness": "manage_legacy_v1_1",
            "non_legacy_denied": true,
            "install_ok": true,
            "replace_batch_rollback_ok": true,
            "replace_batch_commit_ok": true,
            "shutdown_exit_zero": true
        })
    );
    case.success();
}
