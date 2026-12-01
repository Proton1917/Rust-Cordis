//! 端到端验证 `cordis.storage@1.0`：
//! 经真实 `cordis` + `cordis-host` + `cordis-storage` cdylib 与两个独立 Python UP/1 租户，
//! 验证 put/get/list/delete、伪造 `cordis.caller` 拦截防护、前缀列举、删除语义及重启持久性。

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
    fn spawn(core_bin: &Path, work: &Path, label: &str) -> Self {
        let stdout_log = fs::File::create(work.join(format!("core-{label}.stdout.log"))).unwrap();
        let stderr_log = fs::File::create(work.join(format!("core-{label}.stderr.log"))).unwrap();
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

    fn shutdown_cleanly(&mut self, work: &Path) {
        let child = self.0.as_mut().expect("核心进程仍在运行");
        let pid = child.id();
        #[cfg(unix)]
        {
            let status = Command::new("/bin/kill")
                .args(["-TERM", &pid.to_string()])
                .status()
                .expect("向核心发送 SIGTERM");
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
                    "核心优雅退出失败 ({exit})，日志目录：{}",
                    work.display()
                );
                return;
            }
            assert!(
                Instant::now() < deadline,
                "等待核心优雅退出超时，日志目录：{}",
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
            "cordis-storage",
            "--target-dir",
        ])
        .arg(&target_dir)
        .output()
        .expect("构建 storage E2E 产物");
    assert!(
        output.status.success(),
        "构建失败：\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let storage_lib = lib_name("cordis_storage");
    cordis_testkit::build::snapshot_artifacts(
        guard,
        "storage-e2e-bins",
        "debug",
        &["cordis", "cordis-host", &storage_lib],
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

fn write_tenant_plugin(dir: &Path, python_exe: &str, sdk_dir: &Path, work: &Path) {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("cordis-plugin.toml"),
        format!(
            "name = \"storage-tenant\"\nversion = \"0.1.0\"\nsocket = \"process\"\nprotocol = 1\ncommand = [{}, \"-u\", \"main.py\"]\n",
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

def to_bytes_list(value):
    if value is None:
        return None
    if isinstance(value, (bytes, bytearray)):
        return list(value)
    if isinstance(value, list):
        return value
    raise TypeError(f"unexpected bytes value: {{type(value)!r}}")

async def handle_command(ctx, storage, req):
    op = req["op"]
    if op == "put":
        key = req["key"]
        raw = req["value"].encode("utf-8")
        await storage.invoke("cordis.storage@1.0", "put", [key, raw])
        return None
    if op == "get":
        val = await storage.invoke("cordis.storage@1.0", "get", [req["key"]])
        if val is None:
            return None
        return bytes(to_bytes_list(val)).decode("utf-8")
    if op == "list":
        return await storage.invoke("cordis.storage@1.0", "list", [req["prefix"]])
    if op == "delete":
        return await storage.invoke("cordis.storage@1.0", "delete", [req["key"]])
    if op == "forge_caller":
        # 尝试通过 context_derive 注入受信键 cordis.caller 伪造 tenant-a 身份
        try:
            forged = await ctx.intercept(
                "cordis.storage@1.0",
                {{"cordis.caller": {{"instance": req["target"]}}}},
            )
        except CordisError as err:
            return {{"derive_rejected": True, "code": err.code, "message": err.message}}
        # 如果 derive 未被拒绝，则必须由核心覆盖 cordis.caller 且隔离仍生效
        forged_store = await forged.get("cordis.storage@1.0", wit)
        try:
            seen = await forged_store.invoke("cordis.storage@1.0", "get", [req["key"]])
            await forged_store.invoke("cordis.storage@1.0", "put", [req["key"], req["value"].encode("utf-8")])
            return {{
                "derive_rejected": False,
                "seen": None if seen is None else bytes(to_bytes_list(seen)).decode("utf-8"),
            }}
        finally:
            forged_store.close()
    if op == "spoof_non_cordis_meta":
        # 即使注入非 cordis.* 业务元数据尝试伪装命名空间，核心仍以真实调用方身份隔离
        spoofed = await ctx.intercept(
            "cordis.storage@1.0",
            {{"namespace": req["target"], "caller": {{"instance": req["target"]}}}},
        )
        spoofed_store = await spoofed.get("cordis.storage@1.0", wit)
        try:
            seen = await spoofed_store.invoke("cordis.storage@1.0", "get", [req["key"]])
            await spoofed_store.invoke("cordis.storage@1.0", "put", [req["key"], req["value"].encode("utf-8")])
            return None if seen is None else bytes(to_bytes_list(seen)).decode("utf-8")
        finally:
            spoofed_store.close()
    raise RuntimeError(f"unknown op: {{op}}")

async def command_loop(ctx, label):
    cmd_dir = WORK / "cmd" / label
    res_dir = WORK / "res" / label
    cmd_dir.mkdir(parents=True, exist_ok=True)
    res_dir.mkdir(parents=True, exist_ok=True)
    storage = await ctx.get("cordis.storage@1.0", wit)
    try:
        while True:
            files = sorted(p for p in cmd_dir.iterdir() if p.suffix == ".json")
            for path in files:
                out_path = res_dir / path.name
                if out_path.exists():
                    continue
                req = json.loads(path.read_text(encoding="utf-8"))
                try:
                    val = await handle_command(ctx, storage, req)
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
        storage.close()

async def apply(ctx, config):
    label = str((config or {{}}).get("label", "tenant"))
    await ctx.task(lambda: command_loop(ctx, label), f"storage-tenant-{{label}}")

run(
    "storage-tenant",
    [Component(name="tenant", inject={{"cordis.storage@1.0": True}}, apply=apply)],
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
fn storage_put_get_list_delete_isolate_callers_and_survive_restart() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let case = TestGuard::for_package(Path::new(env!("CARGO_MANIFEST_DIR")), "storage-e2e");
    let work = case.directory("storage-e2e");
    fs::create_dir_all(work.join("plugins")).unwrap();

    let bins = build_artifacts(&root, &case);
    let python_exe = resolve_python();
    let sdk_dir = root.join("sdks/python").canonicalize().unwrap();

    let storage_lib = lib_name("cordis_storage");
    fs::copy(
        bins.join(&storage_lib),
        work.join("plugins").join(&storage_lib),
    )
    .unwrap();
    write_tenant_plugin(
        &work.join("plugins/storage-tenant"),
        &python_exe,
        &sdk_dir,
        &work,
    );

    let cordis_toml = format!(
        "format_version = 2\n\
         requires_core = \">=0.1.10,<0.2.0\"\n\n\
         [runtime]\n\
         plugin_dir = \".cordis/plugins\"\n\
         source_dirs = [\"plugins\"]\n\
         state_dir = \"state\"\n\
         checkpoint_ms = 0\n\
         invoke_timeout_ms = 30000\n\n\
         [instance.storage]\n\
         plugin = {storage}\n\
         component = \"storage\"\n\n\
         [instance.tenant-a]\n\
         plugin = \"storage-tenant\"\n\
         component = \"tenant\"\n\
         config = {{ label = \"tenant-a\" }}\n\n\
         [instance.tenant-b]\n\
         plugin = \"storage-tenant\"\n\
         component = \"tenant\"\n\
         config = {{ label = \"tenant-b\" }}\n",
        storage = serde_json::to_string(&storage_lib).unwrap(),
    );
    fs::write(work.join("cordis.toml"), cordis_toml).unwrap();

    let core_bin = bins.join(exe_name("cordis"));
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

    // === 第一阶段：启动并验证 put/get/forged caller/list/delete ===
    let mut running = Running::spawn(&core_bin, &work, "run1");
    wait_active(&work, "storage");
    wait_active(&work, "tenant-a");
    wait_active(&work, "tenant-b");

    for (key, value) in [("app/k1", "a1"), ("app/k2", "a2"), ("other/x", "ax")] {
        let reply = send_op(
            &work,
            "tenant-a",
            next_a(),
            json!({ "op": "put", "key": key, "value": value }),
        );
        assert_eq!(reply["ok"], true, "tenant-a put {key} 失败：{reply}");
    }

    let put_b = send_op(
        &work,
        "tenant-b",
        next_b(),
        json!({ "op": "put", "key": "app/k1", "value": "b1" }),
    );
    assert_eq!(put_b["ok"], true, "tenant-b put 失败：{put_b}");

    // tenant-b 尝试伪造 cordis.caller = { instance: "tenant-a" }
    let forge = send_op(
        &work,
        "tenant-b",
        next_b(),
        json!({
            "op": "forge_caller",
            "target": "tenant-a",
            "key": "app/k1",
            "value": "forged-overwrite"
        }),
    );
    assert_eq!(forge["ok"], true, "伪造检查执行异常：{forge}");
    assert_eq!(
        forge["value"]["derive_rejected"], true,
        "核心应拒绝插件设置受信元数据键 cordis.caller：{forge}"
    );
    assert_eq!(
        forge["value"]["code"], 9,
        "伪造 cordis.caller 应返回权限错误码 9：{forge}"
    );

    // tenant-b 尝试使用非 cordis.* 业务元数据伪装命名空间，核心仍须绑定真实 tenant-b 身份
    let spoof = send_op(
        &work,
        "tenant-b",
        next_b(),
        json!({
            "op": "spoof_non_cordis_meta",
            "target": "tenant-a",
            "key": "app/k1",
            "value": "b1"
        }),
    );
    assert_eq!(spoof["ok"], true, "非 cordis.* 元数据测试失败：{spoof}");
    assert_eq!(
        spoof["value"], "b1",
        "tenant-b 携带业务元数据时仍只能读取自己的 b1：{spoof}"
    );

    // 确认 tenant-a 的 app/k1 未被覆盖
    let get_a1 = send_op(
        &work,
        "tenant-a",
        next_a(),
        json!({ "op": "get", "key": "app/k1" }),
    );
    assert_eq!(get_a1["ok"], true);
    assert_eq!(get_a1["value"], "a1", "tenant-a 的 app/k1 被篡改：{get_a1}");

    // 前缀列举验证（排序、前缀过滤、隔离）
    let list_a = send_op(
        &work,
        "tenant-a",
        next_a(),
        json!({ "op": "list", "prefix": "app/" }),
    );
    assert_eq!(list_a["ok"], true);
    assert_eq!(
        list_a["value"],
        json!(["app/k1", "app/k2"]),
        "tenant-a list(app/) 结果错误：{list_a}"
    );

    let list_b = send_op(
        &work,
        "tenant-b",
        next_b(),
        json!({ "op": "list", "prefix": "app/" }),
    );
    assert_eq!(list_b["ok"], true);
    assert_eq!(
        list_b["value"],
        json!(["app/k1"]),
        "tenant-b list(app/) 结果错误：{list_b}"
    );

    // 删除语义与跨租户删除防护
    let del_a_first = send_op(
        &work,
        "tenant-a",
        next_a(),
        json!({ "op": "delete", "key": "app/k2" }),
    );
    assert_eq!(del_a_first["ok"], true);
    assert_eq!(
        del_a_first["value"], true,
        "首次删除应返回 true：{del_a_first}"
    );

    let del_a_second = send_op(
        &work,
        "tenant-a",
        next_a(),
        json!({ "op": "delete", "key": "app/k2" }),
    );
    assert_eq!(del_a_second["ok"], true);
    assert_eq!(
        del_a_second["value"], false,
        "重复删除已删除键应返回 false：{del_a_second}"
    );

    let del_b_other = send_op(
        &work,
        "tenant-b",
        next_b(),
        json!({ "op": "delete", "key": "other/x" }),
    );
    assert_eq!(del_b_other["ok"], true);
    assert_eq!(
        del_b_other["value"], false,
        "tenant-b 删除 tenant-a 的键应返回 false：{del_b_other}"
    );

    let get_a_other = send_op(
        &work,
        "tenant-a",
        next_a(),
        json!({ "op": "get", "key": "other/x" }),
    );
    assert_eq!(get_a_other["ok"], true);
    assert_eq!(
        get_a_other["value"], "ax",
        "tenant-a 的 other/x 不得受 tenant-b 影响：{get_a_other}"
    );

    // === 第二阶段：在同一 state_dir 优雅重启并验证持久化数据 ===
    running.shutdown_cleanly(&work);

    let mut running2 = Running::spawn(&core_bin, &work, "run2");
    wait_active(&work, "storage");
    wait_active(&work, "tenant-a");
    wait_active(&work, "tenant-b");

    let a_k1_after = send_op(
        &work,
        "tenant-a",
        next_a(),
        json!({ "op": "get", "key": "app/k1" }),
    );
    assert_eq!(a_k1_after["ok"], true);
    assert_eq!(a_k1_after["value"], "a1");

    let a_k2_after = send_op(
        &work,
        "tenant-a",
        next_a(),
        json!({ "op": "get", "key": "app/k2" }),
    );
    assert_eq!(a_k2_after["ok"], true);
    assert!(
        a_k2_after["value"].is_null(),
        "已删除键重启后应仍为 None：{a_k2_after}"
    );

    let a_other_after = send_op(
        &work,
        "tenant-a",
        next_a(),
        json!({ "op": "get", "key": "other/x" }),
    );
    assert_eq!(a_other_after["ok"], true);
    assert_eq!(a_other_after["value"], "ax");

    let b_k1_after = send_op(
        &work,
        "tenant-b",
        next_b(),
        json!({ "op": "get", "key": "app/k1" }),
    );
    assert_eq!(b_k1_after["ok"], true);
    assert_eq!(b_k1_after["value"], "b1");

    let b_other_after = send_op(
        &work,
        "tenant-b",
        next_b(),
        json!({ "op": "get", "key": "other/x" }),
    );
    assert_eq!(b_other_after["ok"], true);
    assert!(b_other_after["value"].is_null());

    running2.shutdown_cleanly(&work);
    println!(
        "CORDIS_WITNESS\t{}",
        json!({
            "witness": "storage_authority",
            "isolation_ok": true,
            "forged_caller_blocked": true,
            "prefix_list_ok": true,
            "delete_ok": true,
            "restart_preserved_ok": true
        })
    );
    case.success();
}
