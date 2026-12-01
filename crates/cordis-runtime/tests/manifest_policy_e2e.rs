//! 端到端验证清单策略（`cordis_artifact::{resolve_native_identity, process_protocol}` 与
//! `cordis_runtime::manifest`）全部决策分支，并经真实 `cordis` + `cordis-host` + `kv-mem` +
//! Python UP/1 进程插件验证：
//! - 省略 `protocol` 的进程插件默认协商 UP/1 并正常激活；
//! - `source_dirs` 中声明 `protocol = 2` 的坏插件在发现阶段被拒收并写入诊断，不影响健康同胞；
//! - 声明 `requires_version = "~0.1"` 且省略 `name`/`version` 的原生清单从描述符推导身份并正常提供服务；
//! - 不兼容版本候选在 `install` 阶段被拒收，运行时坏候选 `replace` 回滚且健康同胞保持纪元与数据。

use cordis_artifact::{process_protocol, resolve_native_identity};
use cordis_runtime::manifest::{self, Entry};
use cordis_testkit::cleanup::TestGuard;
use semver::VersionReq;
use serde_json::{Value, json};
use std::{
    fs, io,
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
            "kv-mem",
            "--target-dir",
        ])
        .arg(&target_dir)
        .output()
        .expect("构建 manifest policy E2E 产物");
    assert!(
        output.status.success(),
        "构建失败：\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let kv_lib = lib_name("kv_mem");
    cordis_testkit::build::snapshot_artifacts(
        guard,
        "manifest-policy-e2e-bins",
        "debug",
        &["cordis", "cordis-host", &kv_lib],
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

fn instance_revision(work: &Path, name: &str) -> u64 {
    let snap = read_status(work).expect("读取 status.json");
    snap["instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == name)
        .and_then(|inst| inst["revision"].as_u64())
        .unwrap_or_else(|| panic!("未找到实例 {name} 的 revision：{snap}"))
}

fn exercise_manifest_policy_branches() {
    // 1. resolve_native_identity 全部分支
    assert_eq!(
        resolve_native_identity(Some("kv"), None, None, "kv", "0.1.1").unwrap(),
        ("kv", "0.1.1")
    );
    let name_conflict = resolve_native_identity(Some("other"), None, None, "kv", "0.1.1")
        .expect_err("名称冲突必须报错");
    assert_eq!(name_conflict.kind(), io::ErrorKind::InvalidInput);
    assert!(
        name_conflict.to_string().contains("名称冲突"),
        "{name_conflict}"
    );

    assert_eq!(
        resolve_native_identity(Some("kv"), Some("0.1.1"), None, "kv", "0.1.1").unwrap(),
        ("kv", "0.1.1")
    );
    let version_conflict = resolve_native_identity(Some("kv"), Some("0.2.0"), None, "kv", "0.1.1")
        .expect_err("固定版本冲突必须报错");
    assert_eq!(version_conflict.kind(), io::ErrorKind::InvalidInput);
    assert!(
        version_conflict.to_string().contains("版本冲突"),
        "{version_conflict}"
    );

    let matching_req = VersionReq::parse("~0.1").unwrap();
    assert_eq!(
        resolve_native_identity(None, None, Some(&matching_req), "kv", "0.1.1").unwrap(),
        ("kv", "0.1.1")
    );
    let mismatch_req = VersionReq::parse(">=0.2.0").unwrap();
    let range_err = resolve_native_identity(None, None, Some(&mismatch_req), "kv", "0.1.1")
        .expect_err("requires_version 不匹配必须报错");
    assert_eq!(range_err.kind(), io::ErrorKind::InvalidInput);
    assert!(range_err.to_string().contains("需要版本"), "{range_err}");

    let invalid_semver = resolve_native_identity(None, None, None, "kv", "not-a-semver")
        .expect_err("非法 semver 必须报错");
    assert_eq!(invalid_semver.kind(), io::ErrorKind::InvalidInput);

    assert_eq!(
        resolve_native_identity(None, None, None, "kv", "0.1.1").unwrap(),
        ("kv", "0.1.1")
    );

    // 2. process_protocol 全部分支
    assert_eq!(process_protocol(None).unwrap(), 1);
    assert_eq!(process_protocol(Some(1)).unwrap(), 1);
    for unsupported in [0_i64, 2, -1] {
        let err =
            process_protocol(Some(unsupported)).expect_err(&format!("UP/{unsupported} 必须被拒绝"));
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(
            err.to_string().contains(&format!("UP/{unsupported}")),
            "{err}"
        );
    }

    // 3. cordis_runtime::manifest::declaration 与 resolve 联动检查
    let inferred_native = manifest::declaration(
        b"socket = \"native\"\nlibrary = \"kv_mem\"\nrequires_version = \"~0.1\"\n",
    )
    .unwrap();
    let resolved_native = inferred_native.resolve(Some(("kv", "0.1.1"))).unwrap();
    assert_eq!(resolved_native.name, "kv");
    assert_eq!(resolved_native.version, "0.1.1");
    assert!(matches!(resolved_native.entry, Entry::Native { .. }));

    let omitted_proto = manifest::parse(
        b"name = \"py-default\"\nversion = \"0.1.0\"\nsocket = \"process\"\ncommand = [\"python\", \"main.py\"]\n",
    )
    .unwrap();
    assert!(matches!(
        omitted_proto.entry,
        Entry::Process { protocol: 1, .. }
    ));

    assert!(
        manifest::declaration(
            b"name = \"bad-proto\"\nversion = \"0.1.0\"\nsocket = \"process\"\nprotocol = 2\ncommand = [\"python\", \"main.py\"]\n"
        )
        .is_err(),
        "清单声明 protocol = 2 必须被拒绝"
    );
    assert!(
        manifest::declaration(
            b"name = \"bad-req\"\nversion = \"0.1.0\"\nsocket = \"process\"\nrequires_version = \"~0.1\"\ncommand = [\"python\", \"main.py\"]\n"
        )
        .is_err(),
        "进程插件声明 requires_version 必须被拒绝"
    );
}

fn write_driver_plugin_omit_protocol(dir: &Path, python_exe: &str, sdk_dir: &Path, work: &Path) {
    fs::create_dir_all(dir).unwrap();
    // 故意省略 `protocol` 字段以验证默认 UP/1 协商
    fs::write(
        dir.join("cordis-plugin.toml"),
        format!(
            "name = \"default-up1-driver\"\nversion = \"0.1.0\"\nsocket = \"process\"\ncommand = [{}, \"-u\", \"main.py\"]\n",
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

def to_bytes(value):
    if value is None:
        return None
    if isinstance(value, (bytes, bytearray)):
        return bytes(value)
    if isinstance(value, list):
        return bytes(value)
    raise TypeError(f"unexpected bytes: {{type(value)!r}}")

async def handle_command(ctx, req):
    op = req["op"]
    if op == "kv_put":
        kv = await ctx.get("kv@1.0", wit)
        try:
            await kv.invoke("kv@1.0", "put", [req["key"], req["value"].encode("utf-8")])
            return True
        finally:
            kv.close()
    if op == "kv_get":
        kv = await ctx.get("kv@1.0", wit)
        try:
            raw = await kv.invoke("kv@1.0", "get", [req["key"]])
            return None if raw is None else to_bytes(raw).decode("utf-8")
        finally:
            kv.close()
    if op == "install":
        manage = await ctx.get("cordis.manage@2.0", wit)
        try:
            return await manage.invoke("cordis.manage@2.0", "install", [req["path"]])
        finally:
            manage.close()
    if op == "replace":
        manage = await ctx.get("cordis.manage@2.0", wit)
        try:
            ticket = await manage.invoke(
                "cordis.manage@2.0", "replace", [req["instance"], req["plugin_ref"]]
            )
            tid = ticket["id"]
            while True:
                outcome = await manage.invoke("cordis.manage@2.0", "result", [tid])
                if outcome is not None and outcome.get("state") != "pending":
                    return outcome
                await asyncio.sleep(0.02)
        finally:
            manage.close()
    if op == "shutdown":
        manage = await ctx.get("cordis.manage@2.0", wit)
        try:
            return await manage.invoke("cordis.manage@2.0", "shutdown", [])
        finally:
            manage.close()
    raise RuntimeError(f"unknown op: {{op}}")

async def handle_probe(ctx, req):
    if req["op"] == "worker_tag":
        worker = await ctx.get("demo.worker@1.0", wit)
        try:
            return await worker.invoke("demo.worker@1.0", "tag", [])
        finally:
            worker.close()
    raise RuntimeError(f"unknown probe op: {{req['op']}}")

async def command_loop(ctx, label, handler):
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
                val = await handler(ctx, req)
                reply = {{"ok": True, "value": val}}
            except CordisError as err:
                reply = {{"ok": False, "code": err.code, "message": err.message}}
            except Exception as exc:
                reply = {{"ok": False, "code": -1, "message": repr(exc)}}
            tmp = out_path.with_suffix(".tmp")
            tmp.write_text(json.dumps(reply, ensure_ascii=False), encoding="utf-8")
            tmp.replace(out_path)
        await asyncio.sleep(0.01)

async def apply_driver(ctx, config):
    await ctx.task(lambda: command_loop(ctx, "driver", handle_command), "default-up1-driver")

async def apply_probe(ctx, config):
    await ctx.task(lambda: command_loop(ctx, "probe", handle_probe), "default-up1-probe")

run(
    "default-up1-driver",
    [
        Component(
            name="driver",
            inject={{"kv@1.0": True, "cordis.manage@2.0": True}},
            apply=apply_driver,
        ),
        Component(
            name="probe",
            inject={{"demo.worker@1.0": False}},
            apply=apply_probe,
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

fn write_worker_plugin(
    dir: &Path,
    python_exe: &str,
    sdk_dir: &Path,
    version: &str,
    tag: &str,
    fail_apply: bool,
) {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("cordis-plugin.toml"),
        format!(
            "name = \"worker-demo\"\nversion = \"{version}\"\nsocket = \"process\"\ncommand = [{}, \"-u\", \"main.py\"]\n",
            serde_json::to_string(python_exe).unwrap()
        ),
    )
    .unwrap();
    let script = format!(
        r#"import sys
sys.path.insert(0, {sdk})
from cordis_sdk import Component, CordisError, run
import cordis_sdk.wit as wit

FAIL_APPLY = {fail}

class WorkerBinding:
    Tagged = wit.Tagged
    SCHEMA = {{
        "services": [{{
            "interface": "demo.worker@1.0",
            "class": "Worker",
            "methods": [{{"name": "tag"}}],
        }}]
    }}

    @staticmethod
    async def dispatch(provider, transport, interface, method, args):
        if method == "tag":
            return "{tag}"
        raise CordisError(3, f"unknown method {{method}}")

async def apply(ctx, config):
    if FAIL_APPLY:
        raise CordisError(1, "broken replacement candidate apply failure")
    await ctx.provide("demo.worker@1.0", object(), WorkerBinding)

run(
    "worker-demo",
    [Component(name="worker", provides=("demo.worker@1.0",), apply=apply)],
    version="{version}",
)
"#,
        sdk = serde_json::to_string(&sdk_dir.to_string_lossy().into_owned()).unwrap(),
        fail = if fail_apply { "True" } else { "False" },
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
fn manifest_policy_all_branches_and_plugin_load_isolation() {
    // 第一部分：穷尽校验 manifest_policy 与 manifest::declaration 所有分支
    exercise_manifest_policy_branches();

    // 第二部分：真实 cordis + cordis-host + kv-mem + Python UP/1 隔离部署验证
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let case = TestGuard::for_package(Path::new(env!("CARGO_MANIFEST_DIR")), "manifest-policy-e2e");
    let work = case.directory("manifest-policy");
    let plugins = work.join("plugins");
    fs::create_dir_all(&plugins).unwrap();

    let bins = build_artifacts(&root, &case);
    let python_exe = resolve_python();
    let sdk_dir = root.join("sdks/python").canonicalize().unwrap();
    let kv_lib = lib_name("kv_mem");

    // 1. 原生插件清单：省略 name/version（由描述符推导）且声明匹配的 requires_version = "~0.1"
    let kv_dir = plugins.join("kv-native");
    fs::create_dir_all(&kv_dir).unwrap();
    fs::copy(bins.join(&kv_lib), kv_dir.join(&kv_lib)).unwrap();
    fs::write(
        kv_dir.join("cordis-plugin.toml"),
        format!(
            "socket = \"native\"\nlibrary = {}\nrequires_version = \"~0.1\"\n",
            serde_json::to_string(&kv_lib).unwrap()
        ),
    )
    .unwrap();

    // 2. Python UP/1 进程插件：省略 protocol，验证默认 UP/1 协商成功
    write_driver_plugin_omit_protocol(
        &plugins.join("default-up1-driver"),
        &python_exe,
        &sdk_dir,
        &work,
    );
    write_worker_plugin(
        &plugins.join("worker-demo"),
        &python_exe,
        &sdk_dir,
        "0.1.0",
        "worker-v1",
        false,
    );

    // 3. 故意在 source_dirs 中放入 protocol = 2 的坏插件，验证发现阶段拒收并记录诊断，不影响健康同胞
    let bad_proto_dir = plugins.join("bad-proto-v2");
    fs::create_dir_all(&bad_proto_dir).unwrap();
    fs::write(
        bad_proto_dir.join("cordis-plugin.toml"),
        format!(
            "name = \"bad-proto\"\nversion = \"0.1.0\"\nsocket = \"process\"\nprotocol = 2\ncommand = [{}, \"-u\", \"main.py\"]\n",
            serde_json::to_string(&python_exe).unwrap()
        ),
    )
    .unwrap();
    fs::write(bad_proto_dir.join("main.py"), "raise SystemExit(1)\n").unwrap();

    // 4. 构造两份替换候选（置于 source_dirs 外）：
    //    - incompatible-kv：原生清单 requires_version = ">=9.0.0"（与 kv-mem 0.1.1 不兼容）
    //    - broken-worker：激活期失败的坏候选，触发运行时回滚
    let bad_req_kv_dir = work.join("candidate-incompatible-kv");
    fs::create_dir_all(&bad_req_kv_dir).unwrap();
    fs::copy(bins.join(&kv_lib), bad_req_kv_dir.join(&kv_lib)).unwrap();
    fs::write(
        bad_req_kv_dir.join("cordis-plugin.toml"),
        format!(
            "socket = \"native\"\nlibrary = {}\nrequires_version = \">=9.0.0\"\n",
            serde_json::to_string(&kv_lib).unwrap()
        ),
    )
    .unwrap();

    let broken_worker_dir = work.join("candidate-broken-worker");
    write_worker_plugin(
        &broken_worker_dir,
        &python_exe,
        &sdk_dir,
        "0.2.0",
        "worker-broken",
        true,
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

[instance.kv-store]
plugin = \"kv-native\"
component = \"kv-store\"

[instance.worker]
plugin = \"worker-demo\"
component = \"worker\"

[instance.driver]
plugin = \"default-up1-driver\"
component = \"driver\"
grants = { \"cordis.manage@2\" = [\"install\", \"replace\", \"shutdown\"] }

[instance.probe]
plugin = \"default-up1-driver\"
component = \"probe\"
";
    fs::write(work.join("cordis.toml"), cordis_toml).unwrap();

    let core_bin = bins.join(exe_name("cordis"));
    let mut running = Running::spawn(&core_bin, &work);

    wait_active(&work, "kv-store");
    wait_active(&work, "worker");
    wait_active(&work, "driver");
    wait_active(&work, "probe");

    // 校验 status.json 中已记录 bad-proto-v2 的 UP/2 发现诊断，而健康同胞保持 active
    let snap0 = read_status(&work).unwrap();
    let proto_err = snap0["plugin_errors"]["bad-proto-v2"]
        .as_str()
        .unwrap_or_else(|| panic!("status.json 缺少 bad-proto-v2 发现错误诊断：{snap0}"));
    assert!(
        proto_err.contains("UP/2"),
        "bad-proto-v2 诊断应明确指出 UP/2：{proto_err}"
    );

    let kv_rev_before = instance_revision(&work, "kv-store");

    let mut seq = 1u64;
    let mut seq_probe = 1u64;
    let mut next_seq = || {
        let id = seq;
        seq += 1;
        id
    };
    let mut next_probe = || {
        let id = seq_probe;
        seq_probe += 1;
        id
    };

    // 校验 native kv-store（通过 requires_version = "~0.1" 清单加载）可正常写入和读取
    let put_res = send_op(
        &work,
        "driver",
        next_seq(),
        json!({ "op": "kv_put", "key": "sibling-key", "value": "preserved-value" }),
    );
    assert_eq!(put_res["ok"], true, "kv_put 失败：{put_res}");

    let get_res = send_op(
        &work,
        "driver",
        next_seq(),
        json!({ "op": "kv_get", "key": "sibling-key" }),
    );
    assert_eq!(get_res["ok"], true);
    assert_eq!(get_res["value"], "preserved-value", "{get_res}");

    let worker_before = send_op(&work, "probe", next_probe(), json!({ "op": "worker_tag" }));
    assert_eq!(worker_before["ok"], true);
    assert_eq!(worker_before["value"], "worker-v1", "{worker_before}");

    // 尝试 install 不兼容的 requires_version = ">=9.0.0" 原生候选 -> 必须在 install 边界被拒收
    let bad_install = send_op(
        &work,
        "driver",
        next_seq(),
        json!({
            "op": "install",
            "path": bad_req_kv_dir.to_string_lossy().into_owned()
        }),
    );
    assert_eq!(
        bad_install["ok"], false,
        "不满足 requires_version 的原生候选不得通过 install：{bad_install}"
    );

    // 安装并尝试用激活期失败的坏候选替换 worker -> 必须回滚恢复 worker-v1，且 kv-store 纪元与数据完全不变
    let install_broken = send_op(
        &work,
        "driver",
        next_seq(),
        json!({
            "op": "install",
            "path": broken_worker_dir.to_string_lossy().into_owned()
        }),
    );
    assert_eq!(
        install_broken["ok"], true,
        "安装坏候选（合法清单）应返回引用：{install_broken}"
    );
    let broken_ref = install_broken["value"].as_str().unwrap().to_owned();

    let replace_res = send_op(
        &work,
        "driver",
        next_seq(),
        json!({
            "op": "replace",
            "instance": "worker",
            "plugin_ref": broken_ref
        }),
    );
    assert_eq!(
        replace_res["ok"], true,
        "replace 票据执行异常：{replace_res}"
    );
    assert!(
        matches!(
            replace_res["value"]["state"].as_str(),
            Some("restored" | "rejected")
        ),
        "坏候选替换必须回滚或拒绝：{replace_res}"
    );

    wait_active(&work, "worker");
    wait_active(&work, "kv-store");

    let worker_after = send_op(&work, "probe", next_probe(), json!({ "op": "worker_tag" }));
    assert_eq!(worker_after["ok"], true);
    assert_eq!(
        worker_after["value"], "worker-v1",
        "坏候选回滚后 worker 必须保持 worker-v1：{worker_after}"
    );

    let kv_rev_after = instance_revision(&work, "kv-store");
    assert_eq!(
        kv_rev_after, kv_rev_before,
        "健康同胞 kv-store 纪元不得受坏候选替换影响"
    );
    let get_after = send_op(
        &work,
        "driver",
        next_seq(),
        json!({ "op": "kv_get", "key": "sibling-key" }),
    );
    assert_eq!(get_after["ok"], true);
    assert_eq!(
        get_after["value"], "preserved-value",
        "健康同胞 kv-store 数据必须完好保留：{get_after}"
    );

    let shutdown = send_op(&work, "driver", next_seq(), json!({ "op": "shutdown" }));
    assert_eq!(shutdown["ok"], true, "shutdown 失败：{shutdown}");
    running.wait_exit_zero(&work);

    println!(
        "CORDIS_WITNESS\t{}",
        json!({
            "witness": "plugin_load",
            "manifest_policy_all_branches_ok": true,
            "default_up1_ok": true,
            "bad_protocol_rejected": true,
            "healthy_sibling_preserved": true
        })
    );
    case.success();
}
