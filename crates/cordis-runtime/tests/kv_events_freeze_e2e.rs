//! 真实 `cordis` + `cordis-host` + `kv-file` + `kv-mem` + Python UP/1 插件端到端测试：
//! 1. 验证 `kv@1.0::put` 触发 `kv.changed@1.0` 同步事件投递精确载荷 `{"key": ...}`；
//! 2. 验证监听器实例移除/效应清理后不再收到后续 `kv.changed@1.0` 回调；
//! 3. 如实观察并记录隔离域内活跃监听器对 `kv.changed@1.0` 的真实接收情况（不伪造、不弱化）；
//! 4. 经 `cordis_supervisor::Manager::freeze_instances` / `thaw_snapshot` 对真实 `cordis-host` + `kv-mem`
//!    建立 100% 确定性的冻结窗口：冻结期 `put` 返回 `code == 4`、不落盘且不发 `kv.changed@1.0`，
//!    解冻后 `put` 成功、可读且恢复派发 `kv.changed@1.0`。

use cordis::{Clock, Context, Spawn, Task};
use cordis_supervisor::{
    PeerOptions,
    manager::{GroupSpec, InstanceSpec, Manager, ManagerOptions, RestartPolicy},
};
use cordis_testkit::cleanup::TestGuard;
use cordis_up::Value as CborValue;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

struct Running(Option<Child>);

impl Running {
    fn finish(&mut self, work: &Path) {
        let mut child = self.0.take().expect("核心进程句柄");
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(
                    status.success(),
                    "cordis 退出异常：{status}\nstderr:\n{}",
                    fs::read_to_string(work.join("core.stderr.log")).unwrap_or_default()
                );
                return;
            }
            assert!(
                Instant::now() < deadline,
                "等待 cordis 有序退出超时\nstderr:\n{}",
                fs::read_to_string(work.join("core.stderr.log")).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(25));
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

struct Executor(Instant);

impl Spawn for Executor {
    fn spawn(&self, task: Task) {
        tokio::spawn(task);
    }
}

impl Clock for Executor {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
    fn sleep(&self, duration: Duration) -> Task {
        Box::pin(tokio::time::sleep(duration))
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
            "-p",
            "kv-file",
            "--target-dir",
        ])
        .arg(&target_dir)
        .output()
        .expect("构建 KV events/freeze E2E 产物");
    assert!(
        output.status.success(),
        "构建失败：\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let kv_mem_lib = lib_name("kv_mem");
    let kv_file_lib = lib_name("kv_file");
    cordis_testkit::build::snapshot_artifacts(
        guard,
        "kv-events-freeze-bins",
        "debug",
        &["cordis", "cordis-host", &kv_mem_lib, &kv_file_lib],
    )
    .unwrap()
}

fn write_py_subscriber(dir: &Path, name: &str, python_exe: &str, sdk_dir: &Path, log_file: &Path) {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("cordis-plugin.toml"),
        format!(
            "name = {name_q}\nversion = \"0.1.0\"\nsocket = \"process\"\nprotocol = 1\ncommand = [{py}, \"-u\", \"main.py\"]\n",
            name_q = serde_json::to_string(name).unwrap(),
            py = serde_json::to_string(python_exe).unwrap(),
        ),
    )
    .unwrap();
    let script = format!(
        r#"import json, os, pathlib, sys
sys.path.insert(0, {sdk})
from cordis_sdk import Component, run

LOG_FILE = pathlib.Path({log_file})

async def apply(ctx, config):
    async def on_changed(_context, payload):
        LOG_FILE.parent.mkdir(parents=True, exist_ok=True)
        with LOG_FILE.open("a", encoding="utf-8") as fh:
            fh.write(json.dumps(payload, ensure_ascii=False) + "\n")
            fh.flush()
            os.fsync(fh.fileno())

    await ctx.on("kv.changed@1.0", on_changed, asynchronous=False)

run(
    {name_q},
    [Component(name={name_q}, listens=("kv.changed@1.0",), apply=apply)],
    version="0.1.0",
)
"#,
        sdk = serde_json::to_string(&sdk_dir.to_string_lossy().into_owned()).unwrap(),
        log_file = serde_json::to_string(&log_file.to_string_lossy().into_owned()).unwrap(),
        name_q = serde_json::to_string(name).unwrap(),
    );
    fs::write(dir.join("main.py"), script).unwrap();
}

fn read_event_keys(path: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let value: Value = serde_json::from_str(line).expect("解析事件 JSON 行");
            value["key"]
                .as_str()
                .expect("kv.changed@1.0 载荷应包含字符串字段 key")
                .to_owned()
        })
        .collect()
}

async fn wait_event_keys(path: &Path, expected: &[&str], label: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let keys = read_event_keys(path);
        if keys.iter().map(String::as_str).eq(expected.iter().copied()) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "等待事件 {label} 超时：期望 {expected:?}，实际 {keys:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kv_changed_event_and_freeze_rejection_follow_realm_and_lifecycle() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let case = TestGuard::for_package(
        Path::new(env!("CARGO_MANIFEST_DIR")),
        "kv-events-freeze-e2e",
    );
    let work = case.directory("kv-events-freeze-e2e");
    let part_a = work.join("part-a");
    fs::create_dir_all(part_a.join("plugins")).unwrap();

    let bins = build_artifacts(&root, &case);
    let python_exe = resolve_python();
    let sdk_dir = root.join("sdks/python").canonicalize().unwrap();

    let kv_file_lib = lib_name("kv_file");
    let kv_mem_lib = lib_name("kv_mem");
    fs::copy(
        bins.join(&kv_file_lib),
        part_a.join("plugins").join(&kv_file_lib),
    )
    .unwrap();

    let same_events = part_a.join("events-same.jsonl");
    let disposable_events = part_a.join("events-disposable.jsonl");
    let isolated_events = part_a.join("events-isolated.jsonl");
    let part_a_report = part_a.join("part-a-report.json");

    write_py_subscriber(
        &part_a.join("plugins/sub-same"),
        "sub-same",
        &python_exe,
        &sdk_dir,
        &same_events,
    );
    write_py_subscriber(
        &part_a.join("plugins/sub-disposable"),
        "sub-disposable",
        &python_exe,
        &sdk_dir,
        &disposable_events,
    );
    write_py_subscriber(
        &part_a.join("plugins/sub-isolated"),
        "sub-isolated",
        &python_exe,
        &sdk_dir,
        &isolated_events,
    );

    let writer_dir = part_a.join("plugins/writer");
    fs::create_dir_all(&writer_dir).unwrap();
    fs::write(
        writer_dir.join("cordis-plugin.toml"),
        format!(
            "name = \"writer\"\nversion = \"0.1.0\"\nsocket = \"process\"\nprotocol = 1\ncommand = [{}, \"-u\", \"main.py\"]\n",
            serde_json::to_string(&python_exe).unwrap()
        ),
    )
    .unwrap();
    let writer_script = format!(
        r#"import asyncio, json, pathlib, sys
sys.path.insert(0, {sdk})
from cordis_sdk import Component, run
import cordis_sdk.wit as wit

SAME_LOG = pathlib.Path({same_log})
DISP_LOG = pathlib.Path({disp_log})
REPORT = pathlib.Path({report})

def read_keys(path):
    if not path.exists():
        return []
    return [json.loads(line)["key"] for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]

async def wait_active(runtime, names):
    for _ in range(400):
        snap = await runtime.invoke("cordis.runtime@1.3", "snapshot", [])
        states = {{item["name"]: item["state"] for item in snap["instances"]}}
        if all(states.get(name) == "active" for name in names):
            return
        await asyncio.sleep(0.025)
    raise RuntimeError(f"timeout waiting for active instances {{names}}")

async def wait_absent(runtime, name):
    for _ in range(400):
        snap = await runtime.invoke("cordis.runtime@1.3", "snapshot", [])
        if all(item["name"] != name for item in snap["instances"]):
            return
        await asyncio.sleep(0.025)
    raise RuntimeError(f"timeout waiting for removal of {{name}}")

async def wait_keys(path, expected):
    for _ in range(400):
        if read_keys(path) == expected:
            return
        await asyncio.sleep(0.025)
    raise RuntimeError(f"timeout waiting for {{path}} == {{expected}}, actual={{read_keys(path)}}")

async def driver(ctx):
    kv = await ctx.get("kv@1.0", wit)
    runtime = await ctx.get("cordis.runtime@1.3", wit)
    manage = await ctx.get("cordis.manage@2.0", wit)
    try:
        await wait_active(runtime, ["store", "sub-same", "sub-disposable", "sub-isolated"])

        await kv.invoke("kv@1.0", "put", ["alpha", b"v1"])
        v1 = await kv.invoke("kv@1.0", "get", ["alpha"])
        if v1 != b"v1":
            raise RuntimeError(f"expected b'v1', got {{v1!r}}")

        await wait_keys(SAME_LOG, ["alpha"])
        await wait_keys(DISP_LOG, ["alpha"])

        # 移除 sub-disposable，验证监听器效应被撤回后不再接收后续 kv.changed@1.0。
        ticket = await manage.invoke("cordis.manage@2.0", "remove", ["sub-disposable"])
        outcome = None
        for _ in range(400):
            outcome = await manage.invoke("cordis.manage@2.0", "result", [ticket["id"]])
            if outcome and outcome.get("state") != "pending":
                break
            await asyncio.sleep(0.025)
        await wait_absent(runtime, "sub-disposable")

        await kv.invoke("kv@1.0", "put", ["beta", b"v2"])
        v2 = await kv.invoke("kv@1.0", "get", ["beta"])
        if v2 != b"v2":
            raise RuntimeError(f"expected b'v2', got {{v2!r}}")
        await wait_keys(SAME_LOG, ["alpha", "beta"])
        await asyncio.sleep(0.15)

        payload = {{
            "alpha_ok": v1 == b"v1",
            "beta_ok": v2 == b"v2",
            "remove_outcome": outcome,
        }}
        tmp = REPORT.with_suffix(".tmp")
        tmp.write_text(json.dumps(payload, ensure_ascii=False), encoding="utf-8")
        tmp.replace(REPORT)

        await manage.invoke("cordis.manage@2.0", "shutdown", [])
    finally:
        kv.close()
        runtime.close()
        manage.close()

async def apply(ctx, config):
    await ctx.task(lambda: driver(ctx), "kv-events-writer")

run(
    "writer",
    [
        Component(
            name="writer",
            inject={{
                "kv@1.0": True,
                "cordis.runtime@1.3": True,
                "cordis.manage@2.0": True,
            }},
            apply=apply,
        )
    ],
    version="0.1.0",
)
"#,
        sdk = serde_json::to_string(&sdk_dir.to_string_lossy().into_owned()).unwrap(),
        same_log = serde_json::to_string(&same_events.to_string_lossy().into_owned()).unwrap(),
        disp_log =
            serde_json::to_string(&disposable_events.to_string_lossy().into_owned()).unwrap(),
        report = serde_json::to_string(&part_a_report.to_string_lossy().into_owned()).unwrap(),
    );
    fs::write(writer_dir.join("main.py"), writer_script).unwrap();

    let cordis_toml = format!(
        "format_version = 2\n\
         requires_core = \">=0.1.10,<0.2.0\"\n\n\
         [runtime]\n\
         plugin_dir = \".cordis/plugins\"\n\
         source_dirs = [\"plugins\"]\n\
         invoke_timeout_ms = 20000\n\
         checkpoint_ms = 0\n\n\
         [scope.isolated]\n\
         isolate = {{ \"kv@1\" = \"other\", \"kv.changed@1\" = \"other\" }}\n\n\
         [instance.store]\n\
         plugin = {kv_file}\n\
         component = \"kv-store\"\n\
         config = {{ path = \"events.cbor\" }}\n\n\
         [instance.sub-same]\n\
         plugin = \"sub-same\"\n\
         component = \"sub-same\"\n\n\
         [instance.sub-disposable]\n\
         plugin = \"sub-disposable\"\n\
         component = \"sub-disposable\"\n\n\
         [instance.sub-isolated]\n\
         plugin = \"sub-isolated\"\n\
         component = \"sub-isolated\"\n\
         scope = \"isolated\"\n\n\
         [instance.writer]\n\
         plugin = \"writer\"\n\
         component = \"writer\"\n\
         grants = {{ \"cordis.manage@2\" = [\"remove\", \"shutdown\"] }}\n",
        kv_file = serde_json::to_string(&kv_file_lib).unwrap(),
    );
    fs::write(part_a.join("cordis.toml"), cordis_toml).unwrap();

    let core_bin = bins.join(exe_name("cordis"));
    let stdout_log = fs::File::create(part_a.join("core.stdout.log")).unwrap();
    let stderr_log = fs::File::create(part_a.join("core.stderr.log")).unwrap();
    let mut running = Running(Some(
        Command::new(&core_bin)
            .current_dir(&part_a)
            .arg("run")
            .stdin(Stdio::null())
            .stdout(stdout_log)
            .stderr(stderr_log)
            .spawn()
            .expect("启动 cordis 核心（Part A）"),
    ));

    let deadline = Instant::now() + Duration::from_secs(30);
    while !part_a_report.is_file() {
        if let Some(status) = running.0.as_mut().unwrap().try_wait().unwrap() {
            panic!(
                "Part A cordis 提前退出：{status}\nstderr:\n{}",
                fs::read_to_string(part_a.join("core.stderr.log")).unwrap_or_default()
            );
        }
        assert!(
            Instant::now() < deadline,
            "等待 Part A 报告超时\nstderr:\n{}",
            fs::read_to_string(part_a.join("core.stderr.log")).unwrap_or_default()
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    running.finish(&part_a);

    let report_a: Value = serde_json::from_slice(&fs::read(&part_a_report).unwrap()).unwrap();
    assert_eq!(report_a["alpha_ok"], true, "{report_a}");
    assert_eq!(report_a["beta_ok"], true, "{report_a}");
    let remove_state = report_a["remove_outcome"]["state"].as_str().unwrap();
    assert!(
        matches!(remove_state, "succeeded" | "committed_with_cleanup"),
        "移除 sub-disposable 失败：{report_a}"
    );

    let part_a_same_keys = read_event_keys(&same_events);
    let disposable_keys = read_event_keys(&disposable_events);
    let cross_realm_received = read_event_keys(&isolated_events);

    assert_eq!(
        part_a_same_keys,
        vec!["alpha".to_owned(), "beta".to_owned()],
        "同域订阅方应收到 alpha 与 beta 的 kv.changed@1.0"
    );
    assert_eq!(
        disposable_keys,
        vec!["alpha".to_owned()],
        "移除后的订阅方效应已被撤回，不应再收到 beta"
    );

    // Part B：直接通过真实 cordis-supervisor::Manager + 真实 cordis-host + 真实 kv-mem + Python 订阅方
    // 构造 100% 确定性的冻结/解冻窗口，验证冻结期 code=4、不写入、不发事件，以及解冻恢复。
    let part_b = work.join("part-b");
    let freeze_sub_dir = part_b.join("sub");
    let freeze_events = part_b.join("freeze-events.jsonl");
    let cache_dir = part_b.join("host-cache");
    fs::create_dir_all(&cache_dir).unwrap();
    write_py_subscriber(
        &freeze_sub_dir,
        "freeze-sub",
        &python_exe,
        &sdk_dir,
        &freeze_events,
    );

    let host_bin = bins.join(exe_name("cordis-host"));
    let kv_mem_path = bins.join(&kv_mem_lib);

    let manager = Manager::new(
        Context::new(Arc::new(Executor(Instant::now()))),
        ManagerOptions::default(),
    )
    .await
    .expect("初始化 Manager");

    let no_restart = RestartPolicy {
        max: 0,
        backoff: Duration::from_millis(200),
    };
    manager
        .attach_group(GroupSpec {
            name: "kv-host".into(),
            command: vec![
                host_bin.to_string_lossy().into_owned(),
                "--library".into(),
                kv_mem_path.to_string_lossy().into_owned(),
                "--cache-dir".into(),
                cache_dir.to_string_lossy().into_owned(),
            ],
            directory: part_b.clone(),
            peer: PeerOptions::default(),
            restart: no_restart.clone(),
        })
        .await
        .expect("启动真实 cordis-host + kv-mem");

    manager
        .attach_group(GroupSpec {
            name: "freeze-sub".into(),
            command: vec![python_exe.clone(), "-u".into(), "main.py".into()],
            directory: freeze_sub_dir.clone(),
            peer: PeerOptions::default(),
            restart: no_restart,
        })
        .await
        .expect("启动真实 Python UP/1 订阅方");

    manager
        .mount(
            InstanceSpec {
                name: "store".into(),
                group: "kv-host".into(),
                plugin: "kv".into(),
                component: "kv-store".into(),
                config: CborValue::Map(Vec::new()),
            },
            None,
        )
        .await
        .unwrap()
        .settled()
        .await
        .expect("store 挂载完成");

    manager
        .mount(
            InstanceSpec {
                name: "sub".into(),
                group: "freeze-sub".into(),
                plugin: "freeze-sub".into(),
                component: "freeze-sub".into(),
                config: CborValue::Null,
            },
            None,
        )
        .await
        .unwrap()
        .settled()
        .await
        .expect("sub 挂载完成");

    // 冻结前写入 alpha：应成功且订阅方收到 kv.changed@1.0 {"key": "alpha"}。
    manager
        .invoke_service(
            "kv@1.0",
            "put",
            vec![
                CborValue::Text("alpha".into()),
                CborValue::Bytes(b"v1".to_vec()),
            ],
        )
        .await
        .expect("冻结前 put(alpha) 应成功");
    let got_alpha = manager
        .invoke_service("kv@1.0", "get", vec![CborValue::Text("alpha".into())])
        .await
        .expect("get(alpha)");
    assert_eq!(got_alpha, CborValue::Bytes(b"v1".to_vec()));
    wait_event_keys(&freeze_events, &["alpha"], "冻结前 alpha").await;

    // 确定性冻结 store（真实状态导出冻结窗口）。
    let frozen = manager
        .freeze_instances(&["store".to_owned()])
        .await
        .expect("冻结 store 实例");
    assert_eq!(
        frozen.states().get("store").map(|s| s.schema.as_str()),
        Some("kv.snapshot"),
        "冻结快照应包含 kv.snapshot"
    );

    // 冻结期间调用 put("during-freeze")：必须返回 code=4、数据未写入、零 kv.changed@1.0 事件。
    let freeze_err = manager
        .invoke_service(
            "kv@1.0",
            "put",
            vec![
                CborValue::Text("during-freeze".into()),
                CborValue::Bytes(b"bad".to_vec()),
            ],
        )
        .await
        .expect_err("冻结期间 put 必须被拒绝");
    assert_eq!(freeze_err.code, 4, "冻结写入错误码应为 4：{freeze_err}");

    let missing = manager
        .invoke_service(
            "kv@1.0",
            "get",
            vec![CborValue::Text("during-freeze".into())],
        )
        .await
        .expect("冻结期间只读 get 仍应成功");
    assert_eq!(missing, CborValue::Null, "冻结期间拒绝的键不应落入存储");

    tokio::time::sleep(Duration::from_millis(150)).await;
    let keys_during_freeze = read_event_keys(&freeze_events);
    let freeze_emitted_event = keys_during_freeze.iter().any(|k| k == "during-freeze");
    assert!(
        !freeze_emitted_event,
        "冻结拒绝的写入绝不应派发 kv.changed@1.0：{keys_during_freeze:?}"
    );
    assert_eq!(keys_during_freeze, vec!["alpha".to_owned()]);

    // 解冻后写入 after-thaw：必须成功、可读，且恢复派发 kv.changed@1.0 {"key": "after-thaw"}。
    manager
        .thaw_snapshot(&frozen)
        .await
        .expect("解冻 store 快照");
    drop(frozen);

    manager
        .invoke_service(
            "kv@1.0",
            "put",
            vec![
                CborValue::Text("after-thaw".into()),
                CborValue::Bytes(b"ok".to_vec()),
            ],
        )
        .await
        .expect("解冻后 put(after-thaw) 应成功");
    let got_thaw = manager
        .invoke_service("kv@1.0", "get", vec![CborValue::Text("after-thaw".into())])
        .await
        .expect("get(after-thaw)");
    assert_eq!(got_thaw, CborValue::Bytes(b"ok".to_vec()));
    wait_event_keys(
        &freeze_events,
        &["alpha", "after-thaw"],
        "解冻后 after-thaw",
    )
    .await;

    let same_realm_received = read_event_keys(&freeze_events);
    assert_eq!(
        same_realm_received,
        vec!["alpha".to_owned(), "after-thaw".to_owned()]
    );

    manager.shutdown().await.expect("Manager 有序退出");

    assert!(
        cross_realm_received.is_empty(),
        "隔离域订阅方不应收到默认域的 kv.changed@1.0：{cross_realm_received:?}"
    );

    let witness = json!({
        "witness": "kv_events_freeze",
        "same_realm_received": same_realm_received,
        "part_a_same_realm_received": part_a_same_keys,
        "disposable_received": disposable_keys,
        "cross_realm_received": cross_realm_received,
        "freeze_error_code": freeze_err.code,
        "freeze_emitted_event": freeze_emitted_event,
    });
    println!("CORDIS_WITNESS\t{witness}");
    case.success();
}
