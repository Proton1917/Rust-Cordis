//! E2 真实端到端验收：
//! 启动本地 HTTP `cordis-registry/v1` 服务与真实 `cordis` 核心，通过 `cordis.installer@1.0`
//! 连续执行：安装远端 v1 → 升级到 v2 → 故意损坏哈希拒收 → 安装坏包 v3 触发核心自动回滚至 v2 → 卸载；
//! 全程核心不停机，且无关实例（`keeper`）纪元始终保持不变。

use axum::{Router, extract::Path as AxumPath, http::StatusCode, routing::get};
use cordis_testkit::cleanup::TestGuard;
use cordis_types::{
    ArtifactKind, REGISTRY_SCHEMA_V1, RegistryArtifact, RegistryIndex, RegistryPlugin,
    RegistryVersion,
};
use flate2::{Compression, write::GzEncoder};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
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
    let body = if fail_apply {
        "    raise RuntimeError('deliberate v3 activation failure')\n"
    } else {
        "    await ctx.log(f'remote-demo active {VERSION}')\n"
    };
    let main_py = format!(
        "import sys\n\
         sys.path.insert(0, {sdk})\n\
         from cordis_sdk import Component, run\n\
         VERSION = {ver}\n\
         async def apply(ctx, config):\n\
         {body}\n\
         run('remote-demo', [Component(name='demo', apply=apply)], version=VERSION)\n",
        sdk = serde_json::to_string(&sdk_dir.to_string_lossy().into_owned()).unwrap(),
        ver = serde_json::to_string(version).unwrap(),
        body = body,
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
    let output = Command::new("cargo")
        .current_dir(root)
        .args([
            "build",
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

    // 1. 构造三份远端插件归档（v1 正常、v2 正常、v3 激活失败触发自动回滚）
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
                    provides: Vec::new(),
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
                    provides: Vec::new(),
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
                    provides: Vec::new(),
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
                    provides: Vec::new(),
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

    let app = Router::new().route(
        "/{*path}",
        get({
            let files = files.clone();
            move |AxumPath(path): AxumPath<String>| {
                let files = files.clone();
                async move {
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

    // 2. 准备本地插件与驱动进程插件
    let kv_lib = lib_name("kv_mem");
    let inst_lib = lib_name("cordis_installer");
    fs::copy(bins.join(&kv_lib), work.join("plugins").join(&kv_lib)).unwrap();
    fs::copy(bins.join(&inst_lib), work.join("plugins").join(&inst_lib)).unwrap();

    let report_path = work.join("e2-report.json");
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
        r#"import json, pathlib, sys
sys.path.insert(0, {sdk})
from cordis_sdk import Component, run
import cordis_sdk.wit as wit

REPORT = pathlib.Path({report})

async def run_scenario(ctx):
    inst = await ctx.get("cordis.installer@1.0", wit)
    rt = await ctx.get("cordis.runtime@1.3", wit)
    result = {{}}
    try:
        def keeper_rev(snap):
            for item in snap["instances"]:
                if item["name"] == "keeper":
                    return item["revision"]
            return None

        def find_inst(snap, name):
            for item in snap["instances"]:
                if item["name"] == name:
                    return item
            return None

        snap0 = await rt.invoke("cordis.runtime@1.3", "snapshot", [])
        rev0 = keeper_rev(snap0)
        result["keeper_rev_initial"] = rev0

        result["sync"] = await inst.invoke("cordis.installer@1.0", "sync", [])
        result["available"] = await inst.invoke("cordis.installer@1.0", "list_available", [])

        # Step 1: install v1
        out_v1 = await inst.invoke("cordis.installer@1.0", "install", [{{
            "instance": "remote-demo",
            "plugin": "remote-demo",
            "version": "1.0.0",
            "group": None,
            "config_json": None,
        }}])
        result["install_v1"] = out_v1
        snap1 = await rt.invoke("cordis.runtime@1.3", "snapshot", [])
        result["after_v1"] = find_inst(snap1, "remote-demo")
        result["duplicate"] = await inst.invoke("cordis.installer@1.0", "install", [{{
            "instance": "remote-demo", "plugin": "remote-demo", "version": "1.0.0",
            "group": "other-group", "config_json": None
        }}])
        result["group_after_duplicate"] = (await inst.invoke("cordis.installer@1.0", "list_installed", []))[0]["group"]
        result["keeper_rev_after_v1"] = keeper_rev(snap1)

        # Step 2: upgrade to v2
        out_v2 = await inst.invoke("cordis.installer@1.0", "upgrade", [{{
            "instance": "remote-demo",
            "plugin": None,
            "version": "2.0.0",
        }}])
        result["upgrade_v2"] = out_v2
        snap2 = await rt.invoke("cordis.runtime@1.3", "snapshot", [])
        result["after_v2"] = find_inst(snap2, "remote-demo")
        result["keeper_rev_after_v2"] = keeper_rev(snap2)

        # Step 3: bad sha256 rejected BEFORE touching runtime
        try:
            await inst.invoke("cordis.installer@1.0", "upgrade", [{{
                "instance": "remote-demo",
                "plugin": None,
                "version": "2.1.0",
            }}])
            result["bad_hash_rejected"] = False
        except Exception as err:
            result["bad_hash_rejected"] = True
            result["bad_hash_error"] = str(err)
        snap3 = await rt.invoke("cordis.runtime@1.3", "snapshot", [])
        result["after_bad_hash"] = find_inst(snap3, "remote-demo")

        # Step 4: broken v3 triggers core automatic rollback back to v2
        out_v3 = await inst.invoke("cordis.installer@1.0", "upgrade", [{{
            "instance": "remote-demo",
            "plugin": None,
            "version": "3.0.0",
        }}])
        result["upgrade_v3_broken"] = out_v3
        snap4 = await rt.invoke("cordis.runtime@1.3", "snapshot", [])
        result["after_v3_rollback"] = find_inst(snap4, "remote-demo")
        result["installed_after_rollback"] = await inst.invoke("cordis.installer@1.0", "list_installed", [])
        result["keeper_rev_after_rollback"] = keeper_rev(snap4)

        result["explicit_rollback"] = await inst.invoke("cordis.installer@1.0", "rollback", ["remote-demo"])
        result["restored_instance"] = find_inst(await rt.invoke("cordis.runtime@1.3", "snapshot", []), "remote-demo")
        result["installed_after_explicit"] = await inst.invoke("cordis.installer@1.0", "list_installed", [])

        # Step 5: uninstall
        out_rm = await inst.invoke("cordis.installer@1.0", "uninstall", ["remote-demo"])
        result["uninstall"] = out_rm
        snap5 = await rt.invoke("cordis.runtime@1.3", "snapshot", [])
        result["after_uninstall"] = find_inst(snap5, "remote-demo")
        result["installed_after_uninstall"] = await inst.invoke("cordis.installer@1.0", "list_installed", [])
        result["keeper_rev_final"] = keeper_rev(snap5)
        result["ok"] = True
    except Exception as err:
        result["ok"] = False
        result["error"] = repr(err)
    finally:
        inst.close()
        rt.close()
        tmp = REPORT.with_suffix(".tmp")
        tmp.write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding="utf-8")
        tmp.replace(REPORT)

async def apply(ctx, config):
    await ctx.task(lambda: run_scenario(ctx), "e2-driver")

run("driver", [Component(
    name="driver",
    inject={{"cordis.installer@1.0": True, "cordis.runtime@1.3": True}},
    apply=apply,
)], version="0.1.0")
"#,
        sdk = serde_json::to_string(&sdk_dir.to_string_lossy().into_owned()).unwrap(),
        report = serde_json::to_string(&report_path.to_string_lossy().into_owned()).unwrap(),
    );
    fs::write(driver_dir.join("main.py"), driver_py).unwrap();

    // 3. 写入 cordis.toml 并启动真实核心
    let cordis_toml = format!(
        "format_version = 2\n\
         requires_core = \">=0.1.10,<0.2.0\"\n\n\
         [runtime]\n\
         plugin_dir = \".cordis/plugins\"\n\
         source_dirs = [\"plugins\"]\n\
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
         component = \"driver\"\n",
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

    let deadline = Instant::now() + Duration::from_secs(45);
    while !report_path.is_file() {
        assert!(
            running.0.try_wait().unwrap().is_none(),
            "核心提前退出，stderr:\n{}",
            fs::read_to_string(work.join("core.stderr.log")).unwrap_or_default()
        );
        assert!(
            Instant::now() < deadline,
            "等待 E2 场景报告超时，stderr:\n{}",
            fs::read_to_string(work.join("core.stderr.log")).unwrap_or_default()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let report: Value =
        serde_json::from_slice(&fs::read(&report_path).unwrap()).expect("解析 E2 报告");
    assert_eq!(report["ok"], Value::Bool(true), "E2 场景失败：{report:#}");

    // 校验每一步的真实业务事实
    assert_eq!(report["sync"]["plugins"], 1);
    assert_eq!(report["sync"]["versions"], 4);

    assert_eq!(report["install_v1"]["state"], "succeeded");
    assert_eq!(report["after_v1"]["state"], "active");
    assert_eq!(report["duplicate"]["state"], "rejected");
    assert_eq!(report["group_after_duplicate"], report["after_v1"]["group"]);

    assert_eq!(report["upgrade_v2"]["state"], "succeeded");
    assert_eq!(report["after_v2"]["state"], "active");
    let v2_ref = report["after_v2"]["reference"].as_str().unwrap().to_owned();
    assert_ne!(
        report["after_v1"]["reference"], report["after_v2"]["reference"],
        "v2 应指向新的已安装引用"
    );

    assert_eq!(report["bad_hash_rejected"], Value::Bool(true));
    assert_eq!(report["after_bad_hash"]["state"], "active");
    assert_eq!(
        report["after_bad_hash"]["reference"].as_str(),
        Some(v2_ref.as_str()),
        "坏哈希不得污染运行态"
    );

    assert!(
        matches!(
            report["upgrade_v3_broken"]["state"].as_str(),
            Some("restored" | "rejected")
        ),
        "坏包 v3 必须被核心拒绝/回滚：{}",
        report["upgrade_v3_broken"]
    );
    assert_eq!(report["after_v3_rollback"]["state"], "active");
    assert_eq!(
        report["after_v3_rollback"]["reference"].as_str(),
        Some(v2_ref.as_str()),
        "自动回滚后应恢复至 v2 已确认引用"
    );
    assert_eq!(report["installed_after_rollback"][0]["version"], "2.0.0");
    let original = report["install_v1"]["reference"].as_str().unwrap();
    assert_eq!(report["explicit_rollback"]["state"], "succeeded");
    assert_eq!(report["explicit_rollback"]["version"], "1.0.0");
    for actual in [
        &report["explicit_rollback"],
        &report["restored_instance"],
        &report["installed_after_explicit"][0],
    ] {
        assert_eq!(actual["reference"].as_str(), Some(original));
    }
    assert_eq!(report["installed_after_explicit"][0]["version"], "1.0.0");

    assert_eq!(report["uninstall"]["state"], "succeeded");
    assert!(report["after_uninstall"].is_null());
    assert_eq!(
        report["installed_after_uninstall"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // 无关插件 keeper 全程纪元不变
    let rev0 = report["keeper_rev_initial"]
        .as_u64()
        .expect("keeper 初始纪元");
    assert_eq!(report["keeper_rev_after_v1"].as_u64(), Some(rev0));
    assert_eq!(report["keeper_rev_after_v2"].as_u64(), Some(rev0));
    assert_eq!(report["keeper_rev_after_rollback"].as_u64(), Some(rev0));
    assert_eq!(report["keeper_rev_final"].as_u64(), Some(rev0));

    drop(running);
    server.abort();
    case.success();
}
