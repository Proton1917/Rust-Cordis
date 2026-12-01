//! E2 真实端到端验收：
//! 启动本地 HTTP `cordis-registry/v1` 服务与真实 `cordis` 核心，通过 `cordis.installer@1.0`
//! 连续执行：
//! 1. 首次 `sync()` 成功，随后源站返回 HTTP 500 时 `sync()` 报错且 `list_available()` 保持原有效索引；
//! 2. 安装远端 v1，真实调用其 UP/1 服务 `demo.echo@1.0::{bump,info}` 并校验业务状态；
//! 3. 升级到 v2，校验服务可调用且经 `demo.state@1` 继承 v1 状态计数；
//! 4. 故意损坏哈希拒收与坏包 v3 激活失败触发核心自动回滚至 v2，服务与状态保持不变；
//! 5. 显式 `rollback` 回退至 v1，校验程序版本回退为 v1 且业务状态计数继续保留；
//! 6. `uninstall` 卸载后验证 `demo.echo@1.0` 不可再解析；
//!
//! 全程核心不停机，且无关实例（`keeper`）纪元始终保持不变。

use axum::{Router, extract::Path as AxumPath, http::StatusCode, routing::get};
use cordis_testkit::cleanup::TestGuard;
use cordis_types::{
    ArtifactKind, REGISTRY_SCHEMA_V1, RegistryArtifact, RegistryIndex, RegistryPlugin,
    RegistryVersion,
};
use flate2::{Compression, write::GzEncoder};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn resolve_python_executable() -> String {
    let output = cordis_testkit::python::command()
        .args(["-c", "import sys; print(sys.executable)"])
        .output()
        .expect("查询 Python 解释器路径");
    assert!(
        output.status.success(),
        "Python 解释器查询失败：{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn build_plugin_archive(
    python_exe: &str,
    sdk_dir: &Path,
    version: &str,
    fail_apply: bool,
) -> Vec<u8> {
    let manifest = format!(
        "name = \"remote-demo\"\n\
         version = \"{version}\"\n\
         socket = \"process\"\n\
         protocol = 1\n\
         command = [{}, \"-u\", \"main.py\"]\n",
        serde_json::to_string(python_exe).unwrap(),
    );
    let main_py = format!(
        r#"import sys
sys.path.insert(0, {sdk})
from cordis_sdk import Component, CordisError, run
import cordis_sdk.wit as wit

VERSION = {ver}
FAIL_APPLY = {fail}

class EchoBinding:
    Tagged = wit.Tagged
    SCHEMA = {{
        "services": [{{
            "interface": "demo.echo@1.0",
            "class": "Echo",
            "methods": [{{"name": "info"}}, {{"name": "bump"}}],
        }}]
    }}

    @staticmethod
    async def dispatch(provider, transport, interface, method, args):
        if method == "info":
            return {{"version": VERSION, "count": provider["count"]}}
        if method == "bump":
            provider["frozen"].check()
            provider["count"] += 1
            return provider["count"]
        raise CordisError(3, f"unknown method {{method}}")

async def apply(ctx, config):
    if FAIL_APPLY:
        raise RuntimeError("deliberate v3 activation failure")
    initial = 0
    if ctx.inherited is not None and ctx.inherited.get("schema") == "demo.state@1":
        initial = int(ctx.inherited["data"]["count"])
    state = {{"count": initial, "frozen": None}}
    frozen = await ctx.export_state(
        "demo.state@1",
        1,
        lambda: {{"count": state["count"]}},
    )
    state["frozen"] = frozen
    await ctx.provide("demo.echo@1.0", state, EchoBinding)
    await ctx.log(f"remote-demo active {{VERSION}} count={{state['count']}}")

run(
    "remote-demo",
    [Component(
        name="demo",
        provides=("demo.echo@1.0",),
        state_schema="demo.state@1",
        state_version_min=1,
        state_version_max=1,
        apply=apply,
    )],
    version=VERSION,
)
"#,
        sdk = serde_json::to_string(&sdk_dir.to_string_lossy().into_owned()).unwrap(),
        ver = serde_json::to_string(version).unwrap(),
        fail = if fail_apply { "True" } else { "False" },
    );

    let mut buffer = Vec::new();
    {
        let enc = GzEncoder::new(&mut buffer, Compression::default());
        let mut tar = tar::Builder::new(enc);
        for (name, content) in [
            ("remote-demo/cordis-plugin.toml", manifest.as_bytes()),
            ("remote-demo/main.py", main_py.as_bytes()),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, name, content).unwrap();
        }
        tar.finish().unwrap();
    }
    buffer
}

fn build_workspace_artifacts(root: &Path, guard: &TestGuard) -> PathBuf {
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
            "cordis-installer",
            "--target-dir",
        ])
        .arg(&target_dir)
        .output()
        .expect("构建 E2 运行产物");
    assert!(
        output.status.success(),
        "构建 E2 运行产物失败：\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let kv_lib = format!(
        "{}kv_mem{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    let inst_lib = format!(
        "{}cordis_installer{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    cordis_testkit::build::snapshot_artifacts(
        guard,
        "installer-e2e-bins",
        "debug",
        &["cordis", "cordis-host", &kv_lib, &inst_lib],
    )
    .unwrap()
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

fn read_status(work: &Path) -> Option<Value> {
    fs::read(work.join("state/status.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

async fn wait_active(running: &mut Running, work: &Path, name: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        assert!(
            running.0.try_wait().unwrap().is_none(),
            "核心提前退出，stderr:\n{}",
            fs::read_to_string(work.join("core.stderr.log")).unwrap_or_default()
        );
        if let Some(snap) = read_status(work)
            && let Some(inst) = snap["instances"]
                .as_array()
                .and_then(|arr| arr.iter().find(|item| item["name"] == name))
            && inst["state"] == "active"
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "等待实例 {name} 激活超时，stderr:\n{}",
            fs::read_to_string(work.join("core.stderr.log")).unwrap_or_default()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn send_op(
    running: &mut Running,
    work: &Path,
    instance: &str,
    seq: u64,
    payload: Value,
) -> Value {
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
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        assert!(
            running.0.try_wait().unwrap().is_none(),
            "核心提前退出，stderr:\n{}",
            fs::read_to_string(work.join("core.stderr.log")).unwrap_or_default()
        );
        if let Ok(bytes) = fs::read(&res_path)
            && let Ok(value) = serde_json::from_slice(&bytes)
        {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "等待 {instance} (#{seq}) 响应超时，stderr:\n{}",
            fs::read_to_string(work.join("core.stderr.log")).unwrap_or_default()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn find_inst<'a>(snap: &'a Value, name: &str) -> Option<&'a Value> {
    snap["instances"]
        .as_array()?
        .iter()
        .find(|item| item["name"] == name)
}

fn keeper_rev(snap: &Value) -> u64 {
    find_inst(snap, "keeper")
        .and_then(|item| item["revision"].as_u64())
        .unwrap_or_else(|| panic!("快照缺少 keeper 纪元：{snap}"))
}

#[tokio::test]
async fn installer_remote_install_upgrade_rollback_uninstall_preserves_unrelated_epoch() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let case = TestGuard::for_package(Path::new(env!("CARGO_MANIFEST_DIR")), "installer-e2e");
    let work = case.directory("e2e");
    fs::create_dir_all(work.join("plugins")).unwrap();
    let bins = build_workspace_artifacts(&root, &case);
    let python_exe = resolve_python_executable();
    let sdk_dir = root.join("sdks/python").canonicalize().unwrap();

    // 1. 构造三份远端插件归档（v1 正常提供 demo.echo@1.0 + demo.state@1、v2 正常继承状态、v3 激活失败触发自动回滚）
    let v1_bytes = build_plugin_archive(&python_exe, &sdk_dir, "1.0.0", false);
    let v2_bytes = build_plugin_archive(&python_exe, &sdk_dir, "2.0.0", false);
    let v3_bytes = build_plugin_archive(&python_exe, &sdk_dir, "3.0.0", true);

    let index = RegistryIndex {
        schema: REGISTRY_SCHEMA_V1.into(),
        registry_id: Some("e2-local-http".into()),
        updated_at: Some("2026-11-28T00:00:00Z".into()),
        mirrors: Vec::new(),
        plugins: vec![RegistryPlugin {
            name: "remote-demo".into(),
            description: Some("E2 remote hot-swap verification plugin".into()),
            versions: vec![
                RegistryVersion {
                    version: "1.0.0".into(),
                    requires_core: Some(">=0.1.10,<0.2.0".into()),
                    requires_abi: None,
                    provides: vec!["demo.echo@1.0".into()],
                    inject: Vec::new(),
                    artifacts: BTreeMap::from([(
                        "any".into(),
                        RegistryArtifact {
                            kind: ArtifactKind::TarGz,
                            url: "artifacts/remote-demo-1.0.0.tar.gz".into(),
                            sha256: sha256_hex(&v1_bytes),
                            size: Some(v1_bytes.len() as u64),
                            filename: Some("remote-demo-1.0.0.tar.gz".into()),
                        },
                    )]),
                    verification: None,
                },
                RegistryVersion {
                    version: "2.0.0".into(),
                    requires_core: Some(">=0.1.10,<0.2.0".into()),
                    requires_abi: None,
                    provides: vec!["demo.echo@1.0".into()],
                    inject: Vec::new(),
                    artifacts: BTreeMap::from([(
                        "any".into(),
                        RegistryArtifact {
                            kind: ArtifactKind::TarGz,
                            url: "artifacts/remote-demo-2.0.0.tar.gz".into(),
                            sha256: sha256_hex(&v2_bytes),
                            size: Some(v2_bytes.len() as u64),
                            filename: Some("remote-demo-2.0.0.tar.gz".into()),
                        },
                    )]),
                    verification: None,
                },
                RegistryVersion {
                    version: "2.1.0".into(),
                    requires_core: Some(">=0.1.10,<0.2.0".into()),
                    requires_abi: None,
                    provides: vec!["demo.echo@1.0".into()],
                    inject: Vec::new(),
                    artifacts: BTreeMap::from([(
                        "any".into(),
                        RegistryArtifact {
                            kind: ArtifactKind::TarGz,
                            url: "artifacts/remote-demo-2.0.0.tar.gz".into(),
                            sha256: "f".repeat(64),
                            size: Some(v2_bytes.len() as u64),
                            filename: Some("remote-demo-2.1.0.tar.gz".into()),
                        },
                    )]),
                    verification: None,
                },
                RegistryVersion {
                    version: "3.0.0".into(),
                    requires_core: Some(">=0.1.10,<0.2.0".into()),
                    requires_abi: None,
                    provides: vec!["demo.echo@1.0".into()],
                    inject: Vec::new(),
                    artifacts: BTreeMap::from([(
                        "any".into(),
                        RegistryArtifact {
                            kind: ArtifactKind::TarGz,
                            url: "artifacts/remote-demo-3.0.0.tar.gz".into(),
                            sha256: sha256_hex(&v3_bytes),
                            size: Some(v3_bytes.len() as u64),
                            filename: Some("remote-demo-3.0.0.tar.gz".into()),
                        },
                    )]),
                    verification: None,
                },
            ],
        }],
    };
    let mut index_json = b"\xef\xbb\xbf".to_vec();
    index_json.extend(serde_json::to_vec(&index).unwrap());
    let files = Arc::new(BTreeMap::from([
        ("index.json".to_owned(), index_json),
        ("artifacts/remote-demo-1.0.0.tar.gz".to_owned(), v1_bytes),
        ("artifacts/remote-demo-2.0.0.tar.gz".to_owned(), v2_bytes),
        ("artifacts/remote-demo-3.0.0.tar.gz".to_owned(), v3_bytes),
    ]));
    let fail_index = Arc::new(AtomicBool::new(false));

    let app = Router::new().route(
        "/{*path}",
        get({
            let files = files.clone();
            let fail_index = fail_index.clone();
            move |AxumPath(path): AxumPath<String>| {
                let files = files.clone();
                let fail_index = fail_index.clone();
                async move {
                    if path == "index.json" && fail_index.load(Ordering::SeqCst) {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            b"simulated registry 500".to_vec(),
                        );
                    }
                    match files.get(&path) {
                        Some(bytes) => (StatusCode::OK, bytes.clone()),
                        None => (StatusCode::NOT_FOUND, Vec::new()),
                    }
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // 2. 准备本地插件与驱动进程插件（分离 driver 与 echo-caller，避免远端热替换打断驱动任务）
    let kv_lib = lib_name("kv_mem");
    let inst_lib = lib_name("cordis_installer");
    fs::copy(bins.join(&kv_lib), work.join("plugins").join(&kv_lib)).unwrap();
    fs::copy(bins.join(&inst_lib), work.join("plugins").join(&inst_lib)).unwrap();

    let driver_dir = work.join("plugins/driver");
    fs::create_dir_all(&driver_dir).unwrap();
    fs::write(
        driver_dir.join("cordis-plugin.toml"),
        format!(
            "name = \"driver\"\nversion = \"0.1.0\"\nsocket = \"process\"\nprotocol = 1\ncommand = [{}, \"-u\", \"main.py\"]\n",
            serde_json::to_string(&python_exe).unwrap()
        ),
    )
    .unwrap();
    let driver_py = format!(
        r#"import asyncio, json, pathlib, sys
sys.path.insert(0, {sdk})
from cordis_sdk import Component, CordisError, run
import cordis_sdk.wit as wit

WORK = pathlib.Path({work})

async def handle_driver(ctx, req):
    op = req["op"]
    if op == "snapshot":
        rt = await ctx.get("cordis.runtime@1.3", wit)
        try:
            return await rt.invoke("cordis.runtime@1.3", "snapshot", [])
        finally:
            rt.close()
    inst = await ctx.get("cordis.installer@1.0", wit)
    try:
        return await inst.invoke("cordis.installer@1.0", op, req.get("args", []))
    finally:
        inst.close()

async def handle_echo(ctx, req):
    op = req["op"]
    echo = await ctx.get("demo.echo@1.0", wit)
    try:
        return await echo.invoke("demo.echo@1.0", op, req.get("args", []))
    finally:
        echo.close()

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
    await ctx.task(lambda: command_loop(ctx, "driver", handle_driver), "e2-driver")

async def apply_echo_caller(ctx, config):
    await ctx.task(lambda: command_loop(ctx, "echo-caller", handle_echo), "e2-echo-caller")

run(
    "driver",
    [
        Component(
            name="driver",
            inject={{"cordis.installer@1.0": True, "cordis.runtime@1.3": True}},
            apply=apply_driver,
        ),
        Component(
            name="echo-caller",
            inject={{"demo.echo@1.0": False}},
            apply=apply_echo_caller,
        ),
    ],
    version="0.1.0",
)
"#,
        sdk = serde_json::to_string(&sdk_dir.to_string_lossy().into_owned()).unwrap(),
        work = serde_json::to_string(&work.to_string_lossy().into_owned()).unwrap(),
    );
    fs::write(driver_dir.join("main.py"), driver_py).unwrap();

    // 3. 写入 cordis.toml 并启动真实核心
    let cordis_toml = format!(
        "format_version = 2\n\
         requires_core = \">=0.1.10,<0.2.0\"\n\n\
         [runtime]\n\
         plugin_dir = \".cordis/plugins\"\n\
         source_dirs = [\"plugins\"]\n\
         confirm_ms = 0\n\
         invoke_timeout_ms = 30000\n\n\
         [instance.keeper]\n\
         plugin = {kv}\n\
         component = \"kv-store\"\n\n\
         [instance.installer]\n\
         plugin = {inst}\n\
         component = \"installer\"\n\
         grants = {{ \"cordis.manage@2\" = [\"install\", \"add\", \"remove\", \"replace\", \"rollback\"] }}\n\
         config = {{ registries = [\"http://{addr}/index.json\"], sync_on_start = false }}\n\n\
         [instance.driver]\n\
         plugin = \"driver\"\n\
         component = \"driver\"\n\n\
         [instance.echo-caller]\n\
         plugin = \"driver\"\n\
         component = \"echo-caller\"\n",
        kv = serde_json::to_string(&kv_lib).unwrap(),
        inst = serde_json::to_string(&inst_lib).unwrap(),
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

    wait_active(&mut running, &work, "keeper").await;
    wait_active(&mut running, &work, "installer").await;
    wait_active(&mut running, &work, "driver").await;
    wait_active(&mut running, &work, "echo-caller").await;

    let mut seq_drv = 1u64;
    let mut seq_echo = 1u64;
    let mut next_drv = || {
        let id = seq_drv;
        seq_drv += 1;
        id
    };
    let mut next_echo = || {
        let id = seq_echo;
        seq_echo += 1;
        id
    };

    let snap0 = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({ "op": "snapshot" }),
    )
    .await;
    assert_eq!(snap0["ok"], true, "{snap0}");
    let rev0 = keeper_rev(&snap0["value"]);

    // Step 0: 首次 sync 成功，再验证源站返回 HTTP 500 时 sync 报错但 list_available 保持先前有效索引
    let sync_ok = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({ "op": "sync" }),
    )
    .await;
    assert_eq!(sync_ok["ok"], true, "首次 sync 失败：{sync_ok}");
    assert_eq!(sync_ok["value"]["plugins"], 1);
    assert_eq!(sync_ok["value"]["versions"], 4);

    let avail_before = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({ "op": "list_available" }),
    )
    .await;
    assert_eq!(avail_before["ok"], true, "{avail_before}");
    assert_eq!(avail_before["value"].as_array().unwrap().len(), 1);
    assert_eq!(avail_before["value"][0]["name"], "remote-demo");

    fail_index.store(true, Ordering::SeqCst);
    let sync_err = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({ "op": "sync" }),
    )
    .await;
    assert_eq!(
        sync_err["ok"], false,
        "注册表返回 500 时 sync 必须返回错误：{sync_err}"
    );
    let avail_after_err = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({ "op": "list_available" }),
    )
    .await;
    assert_eq!(avail_after_err["ok"], true, "{avail_after_err}");
    assert_eq!(
        avail_after_err["value"], avail_before["value"],
        "失败的 sync 不得破坏先前已同步的有效可用索引"
    );
    fail_index.store(false, Ordering::SeqCst);

    // Step 1: install v1，验证重复安装被拒且 demo.echo@1.0 可调用
    let out_v1 = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({
            "op": "install",
            "args": [{
                "instance": "remote-demo",
                "plugin": "remote-demo",
                "version": "1.0.0",
                "group": null,
                "config_json": null
            }]
        }),
    )
    .await;
    assert_eq!(out_v1["ok"], true, "{out_v1}");
    assert_eq!(out_v1["value"]["state"], "succeeded", "{out_v1}");
    let original_ref = out_v1["value"]["reference"].as_str().unwrap().to_owned();

    let snap1 = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({ "op": "snapshot" }),
    )
    .await;
    let after_v1 = find_inst(&snap1["value"], "remote-demo")
        .expect("v1 安装后快照应含 remote-demo")
        .clone();
    assert_eq!(after_v1["state"], "active");
    assert_eq!(keeper_rev(&snap1["value"]), rev0);

    let duplicate = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({
            "op": "install",
            "args": [{
                "instance": "remote-demo",
                "plugin": "remote-demo",
                "version": "1.0.0",
                "group": "other-group",
                "config_json": null
            }]
        }),
    )
    .await;
    assert_eq!(duplicate["ok"], true, "{duplicate}");
    assert_eq!(duplicate["value"]["state"], "rejected", "{duplicate}");

    let installed_after_dup = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({ "op": "list_installed" }),
    )
    .await;
    assert_eq!(installed_after_dup["value"][0]["group"], after_v1["group"]);

    let bump1 = send_op(
        &mut running,
        &work,
        "echo-caller",
        next_echo(),
        json!({ "op": "bump" }),
    )
    .await;
    assert_eq!(bump1["ok"], true, "v1 bump 失败：{bump1}");
    assert_eq!(bump1["value"], 1, "{bump1}");

    let info1 = send_op(
        &mut running,
        &work,
        "echo-caller",
        next_echo(),
        json!({ "op": "info" }),
    )
    .await;
    assert_eq!(info1["ok"], true, "v1 info 失败：{info1}");
    assert_eq!(info1["value"]["version"], "1.0.0", "{info1}");
    assert_eq!(info1["value"]["count"], 1, "{info1}");

    // Step 2: upgrade to v2，验证状态经 demo.state@1 继承（count == 1），再 bump -> count == 2
    let out_v2 = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({
            "op": "upgrade",
            "args": [{
                "instance": "remote-demo",
                "plugin": null,
                "version": "2.0.0"
            }]
        }),
    )
    .await;
    assert_eq!(out_v2["ok"], true, "{out_v2}");
    assert_eq!(out_v2["value"]["state"], "succeeded", "{out_v2}");

    let snap2 = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({ "op": "snapshot" }),
    )
    .await;
    let after_v2 = find_inst(&snap2["value"], "remote-demo")
        .expect("v2 升级后快照应含 remote-demo")
        .clone();
    assert_eq!(after_v2["state"], "active");
    let v2_ref = after_v2["reference"].as_str().unwrap().to_owned();
    assert_ne!(
        after_v1["reference"], after_v2["reference"],
        "v2 应指向新的已安装引用"
    );
    assert_eq!(keeper_rev(&snap2["value"]), rev0);

    let info2 = send_op(
        &mut running,
        &work,
        "echo-caller",
        next_echo(),
        json!({ "op": "info" }),
    )
    .await;
    assert_eq!(info2["ok"], true, "v2 info 失败：{info2}");
    assert_eq!(info2["value"]["version"], "2.0.0", "{info2}");
    assert_eq!(
        info2["value"]["count"], 1,
        "升级至 v2 必须继承 v1 的业务计数状态：{info2}"
    );

    let bump2 = send_op(
        &mut running,
        &work,
        "echo-caller",
        next_echo(),
        json!({ "op": "bump" }),
    )
    .await;
    assert_eq!(bump2["ok"], true, "v2 bump 失败：{bump2}");
    assert_eq!(bump2["value"], 2, "{bump2}");

    // Step 3: 损坏 sha256 在接触运行时之前被拒收
    let bad_hash = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({
            "op": "upgrade",
            "args": [{
                "instance": "remote-demo",
                "plugin": null,
                "version": "2.1.0"
            }]
        }),
    )
    .await;
    assert_eq!(bad_hash["ok"], false, "坏哈希升级必须被拒收：{bad_hash}");

    let snap3 = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({ "op": "snapshot" }),
    )
    .await;
    let after_bad_hash = find_inst(&snap3["value"], "remote-demo").unwrap();
    assert_eq!(after_bad_hash["state"], "active");
    assert_eq!(
        after_bad_hash["reference"].as_str(),
        Some(v2_ref.as_str()),
        "坏哈希不得污染运行态"
    );

    // Step 4: 坏包 v3 激活失败触发核心自动回滚至 v2
    let out_v3 = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({
            "op": "upgrade",
            "args": [{
                "instance": "remote-demo",
                "plugin": null,
                "version": "3.0.0"
            }]
        }),
    )
    .await;
    assert_eq!(out_v3["ok"], true, "{out_v3}");
    assert!(
        matches!(
            out_v3["value"]["state"].as_str(),
            Some("restored" | "rejected")
        ),
        "坏包 v3 必须被核心拒绝/回滚：{out_v3}"
    );

    let snap4 = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({ "op": "snapshot" }),
    )
    .await;
    let after_v3 = find_inst(&snap4["value"], "remote-demo").unwrap();
    assert_eq!(after_v3["state"], "active");
    assert_eq!(
        after_v3["reference"].as_str(),
        Some(v2_ref.as_str()),
        "自动回滚后应恢复至 v2 已确认引用"
    );
    assert_eq!(keeper_rev(&snap4["value"]), rev0);

    let installed_after_auto = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({ "op": "list_installed" }),
    )
    .await;
    assert_eq!(installed_after_auto["value"][0]["version"], "2.0.0");

    let info_after_v3 = send_op(
        &mut running,
        &work,
        "echo-caller",
        next_echo(),
        json!({ "op": "info" }),
    )
    .await;
    assert_eq!(info_after_v3["ok"], true, "{info_after_v3}");
    assert_eq!(info_after_v3["value"]["version"], "2.0.0");
    assert_eq!(info_after_v3["value"]["count"], 2);

    // Step 4b: 显式 rollback 回退至 v1，校验代码版本回到 1.0.0 且业务状态计数保留为 2
    let explicit_rb = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({ "op": "rollback", "args": ["remote-demo"] }),
    )
    .await;
    assert_eq!(explicit_rb["ok"], true, "{explicit_rb}");
    assert_eq!(explicit_rb["value"]["state"], "succeeded");
    assert_eq!(explicit_rb["value"]["version"], "1.0.0");

    let snap_rb = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({ "op": "snapshot" }),
    )
    .await;
    let restored_inst = find_inst(&snap_rb["value"], "remote-demo").unwrap();
    let installed_after_rb = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({ "op": "list_installed" }),
    )
    .await;
    for actual in [
        &explicit_rb["value"],
        restored_inst,
        &installed_after_rb["value"][0],
    ] {
        assert_eq!(actual["reference"].as_str(), Some(original_ref.as_str()));
    }
    assert_eq!(installed_after_rb["value"][0]["version"], "1.0.0");

    let info_after_rb = send_op(
        &mut running,
        &work,
        "echo-caller",
        next_echo(),
        json!({ "op": "info" }),
    )
    .await;
    assert_eq!(
        info_after_rb["ok"], true,
        "显式回滚后 info 失败：{info_after_rb}"
    );
    assert_eq!(
        info_after_rb["value"]["version"], "1.0.0",
        "显式回滚应恢复 v1 程序版本：{info_after_rb}"
    );
    assert_eq!(
        info_after_rb["value"]["count"], 2,
        "显式回滚应保留业务状态计数 2：{info_after_rb}"
    );

    // Step 5: uninstall 后验证 demo.echo@1.0 不可再解析且 keeper 纪元全程不变
    let out_rm = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({ "op": "uninstall", "args": ["remote-demo"] }),
    )
    .await;
    assert_eq!(out_rm["ok"], true, "{out_rm}");
    assert_eq!(out_rm["value"]["state"], "succeeded", "{out_rm}");

    let snap5 = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({ "op": "snapshot" }),
    )
    .await;
    assert!(find_inst(&snap5["value"], "remote-demo").is_none());
    let installed_final = send_op(
        &mut running,
        &work,
        "driver",
        next_drv(),
        json!({ "op": "list_installed" }),
    )
    .await;
    assert_eq!(installed_final["value"].as_array().unwrap().len(), 0);
    assert_eq!(keeper_rev(&snap5["value"]), rev0);

    let after_uninstall_call = send_op(
        &mut running,
        &work,
        "echo-caller",
        next_echo(),
        json!({ "op": "info" }),
    )
    .await;
    assert_eq!(
        after_uninstall_call["ok"], false,
        "卸载后解析/调用 demo.echo@1.0 必须失败：{after_uninstall_call}"
    );
    assert_eq!(
        after_uninstall_call["code"], 4,
        "卸载后缺席服务应返回错误码 4：{after_uninstall_call}"
    );

    println!(
        "CORDIS_WITNESS\t{}",
        json!({
            "witness": "installer_full",
            "sync_error_preserved": true,
            "install_callable": true,
            "upgrade_callable": true,
            "rollback_restored": true,
            "uninstall_unresolvable": true
        })
    );

    drop(running);
    server.abort();
    case.success();
}
