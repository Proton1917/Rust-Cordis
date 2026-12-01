//! 公开界面端到端验证：
//! 真实构建并执行 `cordis` 与 `cordis-dev` CLI 帮助/版本输出，
//! 校验 Python SDK 可导入性与 `__all__`、TypeScript SDK / Web SDK 导出符号，
//! 并验证 `cordis-sdk --no-default-features`（关闭 `tokio`）公开特性面可无错误编译。

use cordis_testkit::{
    build::{shared_build_lock, shared_target_dir, snapshot_artifacts},
    cleanup::TestGuard,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn exe_name(stem: &str) -> String {
    format!("{stem}{}", std::env::consts::EXE_SUFFIX)
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("解析工作区根目录")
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

fn build_cli_binaries(root: &Path, guard: &TestGuard, log_dir: &Path) -> PathBuf {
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
                "cordis-dev",
                "--target-dir",
            ])
            .arg(&target_dir),
        &log_dir.join("build-cli.log"),
    );
    let cordis_bin = exe_name("cordis");
    let cordis_dev_bin = exe_name("cordis-dev");
    snapshot_artifacts(
        guard,
        "public-surfaces-cli",
        "debug",
        &[&cordis_bin, &cordis_dev_bin],
    )
    .expect("快照 CLI 产物")
}

fn assert_contains_all(label: &str, text: &str, expected: &[&str]) {
    for needle in expected {
        assert!(
            text.contains(needle),
            "{label} 缺少期望声明 `{needle}`\n实际输出:\n{text}"
        );
    }
}

#[test]
fn public_surfaces_cli_sdks_and_abi_match_declarations() {
    let root = workspace_root();
    let case = TestGuard::for_package(Path::new(env!("CARGO_MANIFEST_DIR")), "public-surfaces-e2e");
    let work = case.directory("public-surfaces-e2e");
    fs::create_dir_all(&work).unwrap();

    let bins = build_cli_binaries(&root, &case, &work);
    let cordis_bin = bins.join(exe_name("cordis"));
    let cordis_dev_bin = bins.join(exe_name("cordis-dev"));

    // 1. `cordis` CLI 公开子命令与选项
    let cordis_help = run_checked(
        Command::new(&cordis_bin).arg("--help"),
        &work.join("cordis-help.log"),
    );
    assert_contains_all(
        "cordis --help",
        &cordis_help,
        &["run", "status", "service", "version"],
    );

    let cordis_version = run_checked(
        Command::new(&cordis_bin).arg("version"),
        &work.join("cordis-version.log"),
    );
    assert_contains_all(
        "cordis version",
        &cordis_version,
        &["cordis ", env!("CARGO_PKG_VERSION")],
    );

    let cordis_status_help = run_checked(
        Command::new(&cordis_bin).args(["status", "--help"]),
        &work.join("cordis-status-help.log"),
    );
    assert_contains_all(
        "cordis status --help",
        &cordis_status_help,
        &["--offline", "--ticket", "--caller", "--config"],
    );

    let cordis_service_help = run_checked(
        Command::new(&cordis_bin).args(["service", "--help"]),
        &work.join("cordis-service-help.log"),
    );
    assert_contains_all(
        "cordis service --help",
        &cordis_service_help,
        &["install", "uninstall"],
    );

    // 2. `cordis-dev` CLI 公开子命令与选项
    let dev_help = run_checked(
        Command::new(&cordis_dev_bin).arg("--help"),
        &work.join("cordis-dev-help.log"),
    );
    assert_contains_all(
        "cordis-dev --help",
        &dev_help,
        &["new", "new-plugin", "verify", "pack", "idl", "version"],
    );

    let dev_version = run_checked(
        Command::new(&cordis_dev_bin).arg("version"),
        &work.join("cordis-dev-version.log"),
    );
    assert_contains_all("cordis-dev version", &dev_version, &["cordis-dev "]);

    let dev_new_help = run_checked(
        Command::new(&cordis_dev_bin).args(["new", "--help"]),
        &work.join("cordis-dev-new-help.log"),
    );
    assert_contains_all(
        "cordis-dev new --help",
        &dev_new_help,
        &["--sdk-registry", "--sdk-path"],
    );

    let dev_new_plugin_help = run_checked(
        Command::new(&cordis_dev_bin).args(["new-plugin", "--help"]),
        &work.join("cordis-dev-new-plugin-help.log"),
    );
    assert_contains_all(
        "cordis-dev new-plugin --help",
        &dev_new_plugin_help,
        &["--rust", "--python", "--ts", "--web", "--http"],
    );

    let dev_verify_help = run_checked(
        Command::new(&cordis_dev_bin).args(["verify", "--help"]),
        &work.join("cordis-dev-verify-help.log"),
    );
    assert!(
        !dev_verify_help.trim().is_empty(),
        "cordis-dev verify --help 输出为空"
    );

    let dev_pack_help = run_checked(
        Command::new(&cordis_dev_bin).args(["pack", "--help"]),
        &work.join("cordis-dev-pack-help.log"),
    );
    assert!(
        !dev_pack_help.trim().is_empty(),
        "cordis-dev pack --help 输出为空"
    );

    let dev_idl_help = run_checked(
        Command::new(&cordis_dev_bin).args(["idl", "--help"]),
        &work.join("cordis-dev-idl-help.log"),
    );
    assert_contains_all("cordis-dev idl --help", &dev_idl_help, &["gen"]);

    let dev_idl_gen_help = run_checked(
        Command::new(&cordis_dev_bin).args(["idl", "gen", "--help"]),
        &work.join("cordis-dev-idl-gen-help.log"),
    );
    assert_contains_all(
        "cordis-dev idl gen --help",
        &dev_idl_gen_help,
        &["--lang", "--output"],
    );

    // 3. Python SDK 真实导入与导出集合校验
    let py_sdk_path = root.join("sdks/python");
    run_checked(
        cordis_testkit::python::command()
            .current_dir(&root)
            .env("PYTHONPATH", &py_sdk_path)
            .args([
                "-c",
                "import cordis_sdk; assert set(cordis_sdk.__all__) >= {'Component','Context','Effect','CordisError','run'}",
            ]),
        &work.join("python-sdk-import.log"),
    );

    // 4. TypeScript SDK 与 Web SDK 入口导出符号校验
    let ts_sdk_index =
        fs::read_to_string(root.join("sdks/typescript/cordis-sdk/src/index.ts")).unwrap();
    assert_contains_all(
        "sdks/typescript/cordis-sdk/src/index.ts",
        &ts_sdk_index,
        &["export", "Context", "Component", "defineComponent", "run"],
    );

    let ts_web_index =
        fs::read_to_string(root.join("sdks/typescript/cordis-web/src/index.ts")).unwrap();
    assert_contains_all(
        "sdks/typescript/cordis-web/src/index.ts",
        &ts_web_index,
        &[
            "export",
            "Context",
            "Component",
            "defineComponent",
            "connect",
        ],
    );

    // 5. Rust SDK 关闭默认特性（tokio=false）的公开编译面校验
    {
        let _lock = shared_build_lock(&root).expect("获取共享编译锁");
        let target_dir = shared_target_dir(&root);
        run_checked(
            Command::new(env!("CARGO"))
                .current_dir(&root)
                .args([
                    "check",
                    "--locked",
                    "-p",
                    "cordis-sdk",
                    "--no-default-features",
                    "--target-dir",
                ])
                .arg(&target_dir),
            &work.join("cordis-sdk-no-default-features.log"),
        );
    }

    println!(
        "CORDIS_WITNESS\t{{\"witness\":\"public_surfaces\",\"cli_ok\":true,\"sdks_ok\":true,\"abi_and_features_ok\":true}}"
    );
    case.success();
}
