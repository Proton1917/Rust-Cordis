//! AU-12：发布包离开构建目录后由附带核心直接运行真实 KV 与计数组件。

use cordis_testkit::cleanup::{FixtureLease, SharedFixture, TestGuard};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Tools {
    root: PathBuf,
    binaries: PathBuf,
}

/// Y-3、AU-12：按当前源码构建运行程序，显式产物目录兼容外置 CARGO_TARGET_DIR。
fn tools() -> FixtureLease<Tools> {
    static TOOLS: SharedFixture<Tools> = SharedFixture::new();
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    TOOLS.get_or_init(&root, "pack-tools", |guard| {
        let _build = cordis_testkit::build::shared_build_lock(&root).unwrap();
        let target = cordis_testkit::build::shared_target_dir(&root);
        command(
            Command::new(env!("CARGO"))
                .current_dir(&root)
                .args([
                    "build",
                    "--release",
                    "-p",
                    "cordis-runtime",
                    "-p",
                    "cordis-host",
                    "-p",
                    "cordis-dev",
                    "-p",
                    "kv-mem",
                    "-p",
                    "cordis-http",
                    "--target-dir",
                ])
                .arg(&target),
        );
        let library = format!(
            "{}kv_mem{}",
            std::env::consts::DLL_PREFIX,
            std::env::consts::DLL_SUFFIX
        );
        let binaries = cordis_testkit::build::snapshot_artifacts(
            guard,
            "pack-tools",
            "release",
            &[
                "cordis",
                "cordis-host",
                "cordis-dev",
                &library,
                &format!(
                    "{}cordis_http{}",
                    std::env::consts::DLL_PREFIX,
                    std::env::consts::DLL_SUFFIX
                ),
            ],
        )
        .unwrap();
        Tools {
            root: root.clone(),
            binaries,
        }
    })
}

struct Core(Child);

impl Drop for Core {
    fn drop(&mut self) {
        if self.0.try_wait().unwrap().is_none() {
            self.0.kill().unwrap();
            self.0.wait().unwrap();
        }
    }
}

fn command(command: &mut Command) {
    if Path::new(command.get_program()).file_name() == Some(std::ffi::OsStr::new("cargo")) {
        let project = command
            .get_current_dir()
            .map(Path::to_owned)
            .unwrap_or_else(|| std::env::current_dir().unwrap());
        cordis_testkit::build::remap_paths(command, &project).unwrap();
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{command:?}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn project(label: &str) -> (PathBuf, PathBuf) {
    let root = tools().root.clone();
    let project = root
        .join("target/pack-tests")
        .join(format!("{label}-{}", std::process::id()));
    fs::create_dir_all(&project).unwrap();
    let sdk = toml::Value::String(
        root.join("crates/cordis-sdk")
            .to_string_lossy()
            .into_owned(),
    );
    let api = toml::Value::String(root.join("plugins/kv-api").to_string_lossy().into_owned());
    let memory = toml::Value::String(
        root.join("plugins/kv-mem-component")
            .to_string_lossy()
            .into_owned(),
    );
    let counter = toml::Value::String(
        root.join("plugins/counter-component")
            .to_string_lossy()
            .into_owned(),
    );
    fs::write(project.join("Cargo.toml"), format!("[workspace]\nmembers=['plugins/*']\nresolver='3'\n[workspace.dependencies]\ncordis-sdk={{path={sdk}}}\nkv-api={{path={api}}}\nkv-mem-component={{path={memory}}}\ncounter-component={{path={counter}}}\n")).unwrap();
    for (name, component, source) in [
        (
            "memory",
            "kv-mem-component",
            include_str!("../../../plugins/kv-mem/src/lib.rs"),
        ),
        (
            "counter",
            "counter-component",
            include_str!("../../../plugins/counter/src/lib.rs"),
        ),
    ] {
        let directory = project.join("plugins").join(name);
        fs::create_dir_all(directory.join("src")).unwrap();
        fs::write(directory.join("src/lib.rs"), source).unwrap();
        fs::write(directory.join("Cargo.toml"), format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2024'\n[lib]\ncrate-type=['cdylib']\n[dependencies]\ncordis-sdk.workspace=true\n{component}.workspace=true\n")).unwrap();
    }
    let extension = std::env::consts::DLL_SUFFIX;
    fs::write(project.join("cordis.toml"), format!("requires_core='>=0.1.0,<0.2.0'\n[pack]\nname='pack-native'\nversion='0.1.0'\n[runtime]\nplugin_dir='target/debug'\ncheckpoint_ms=0\n[instance.store]\nplugin='libmemory{extension}'\ncomponent='kv-store'\ngroup='kv'\n[instance.counter]\nplugin='libcounter{extension}'\ncomponent='counter'\ngroup='counter'\n")).unwrap();
    (root, project)
}

/// AU-12：解开的发布目录保留运行程序，源码与开发工具保留在原项目。
fn release(project: &Path, runtime_dir: &Path, sign: bool) -> PathBuf {
    let _build = cordis_testkit::build::shared_build_lock(&tools().root).unwrap();
    let target = if cfg!(target_os = "macos") {
        "aarch64-apple-darwin"
    } else {
        "x86_64-unknown-linux-gnu"
    };
    let mut pack = Command::new(tools().binaries.join("cordis"));
    pack.arg("pack")
        .arg("--project")
        .arg(project)
        .args(["--target", target])
        .arg("--target-dir")
        .arg(cordis_testkit::build::shared_target_dir(&tools().root))
        .arg("--runtime-dir")
        .arg(runtime_dir);
    if sign {
        pack.args(["--sign=-", "--allow-third-party"]);
    }
    command(&mut pack);
    let name = format!("pack-native-0.1.0-{target}");
    let archive = fs::File::open(project.join("dist").join(format!("{name}.tar.gz"))).unwrap();
    let extracted = project.join("delivered");
    fs::create_dir(&extracted).unwrap();
    tar::Archive::new(flate2::read::GzDecoder::new(archive))
        .unpack(&extracted)
        .unwrap();
    let deployed = extracted.join(name);
    assert!(
        !deployed.join("cordis-dev").exists(),
        "发布包由运行程序组成"
    );
    assert!(
        !deployed.join("Cargo.toml").exists(),
        "发布目录独立于项目源码"
    );
    deployed
}

/// AU-12：PATH 只指向发布目录，业务实例从已打包的真实程序进入 Active。
fn activate(project: &Path, deployed: &Path, count: usize) -> Value {
    activate_at(
        project,
        &deployed.join("cordis"),
        deployed,
        &deployed.join("state"),
        count,
    )
}

fn activate_at(
    project: &Path,
    executable: &Path,
    directory: &Path,
    state: &Path,
    count: usize,
) -> Value {
    let log = fs::File::create(project.join("core.log")).unwrap();
    let child = Command::new(executable)
        .current_dir(directory)
        .env_clear()
        .env("PATH", executable.parent().unwrap())
        .env("HOME", project.join("home"))
        .stdout(Stdio::from(log.try_clone().unwrap()))
        .stderr(Stdio::from(log))
        .spawn()
        .unwrap();
    let mut core = Core(child);
    let started = Instant::now();
    let snapshot = loop {
        if let Ok(bytes) = fs::read(state.join("status.json")) {
            let snapshot: Value = serde_json::from_slice(&bytes).unwrap();
            if snapshot["instances"].as_array().is_some_and(|instances| {
                instances.len() == count
                    && instances
                        .iter()
                        .all(|instance| instance["state"] == "active")
            }) {
                break snapshot;
            }
        }
        assert!(
            core.0.try_wait().unwrap().is_none(),
            "核心提前退出：{}",
            fs::read_to_string(project.join("core.log")).unwrap()
        );
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "实例进入 Active 的验收截止时间"
        );
        thread::sleep(Duration::from_millis(20));
    };
    fs::write(
        project.join("accepted.json"),
        serde_json::to_vec_pretty(&snapshot).unwrap(),
    )
    .unwrap();
    command(Command::new("/bin/kill").args(["-TERM", &core.0.id().to_string()]));
    assert!(core.0.wait().unwrap().success());
    snapshot
}

#[test]
fn archive_runs_real_plugins_without_toolchain_or_source() {
    let case = TestGuard::for_package(Path::new(env!("CARGO_MANIFEST_DIR")), "pack-native");
    let _tools = tools().for_case(&case);
    let (_, project) = project("native");
    let project = case.track(project);
    // 两份库导出相同的 Cargo 目标名，业务描述符分别是计数器与内存 KV。
    for (name, component) in [
        ("memory", "kv-mem-component"),
        ("counter", "counter-component"),
    ] {
        let path = project.join("plugins").join(name).join("Cargo.toml");
        let mut package: toml::Table = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        package["lib"]
            .as_table_mut()
            .unwrap()
            .insert("name".into(), "shared".into());
        package["dependencies"][component]
            .as_table_mut()
            .unwrap()
            .insert("optional".into(), true.into());
        package.insert(
            "features".into(),
            toml::Value::Table(
                toml::from_str(&format!(
                    "default=['component']\ncomponent=['dep:{component}']"
                ))
                .unwrap(),
            ),
        );
        fs::write(path, toml::to_string_pretty(&package).unwrap()).unwrap();
    }
    let deployment = project.join("deployment");
    fs::create_dir(&deployment).unwrap();
    let config = deployment.join("cordis.toml");
    let base = "format_version=2\n[build]\nworkspace='../Cargo.toml'\n[pack]\nname='pack-native'\n[runtime]\ncheckpoint_ms=0\n";
    fs::write(
        &config,
        format!("{base}[instance.store]\nplugin='shared'\n"),
    )
    .unwrap();
    let error = {
        let _lock = cordis_testkit::build::shared_build_lock(&tools().root).unwrap();
        pack_command(&tools(), &deployment).output().unwrap()
    };
    let diagnostic = String::from_utf8_lossy(&error.stderr);
    assert!(
        !error.status.success()
            && diagnostic.contains("build.plugins")
            && diagnostic.contains("memory")
            && diagnostic.contains("counter"),
        "{diagnostic}"
    );
    fs::write(
        &config,
        format!(
            "{base}
[build.plugins.store]
package='memory'
target='shared'
[build.plugins.counter]
package='counter'
target='shared'
[instance.store]
plugin='store'
component='kv-store'
[instance.counter]
plugin='counter'
component='counter'
"
        ),
    )
    .unwrap();
    let store_source = deployment.join("plugins/store");
    fs::create_dir_all(&store_source).unwrap();
    fs::write(
        store_source.join("cordis-plugin.toml"),
        "socket='native'\nlibrary='shared'\nrequires_version='~0.1'\n",
    )
    .unwrap();
    let deployed = release(&deployment, &tools().binaries, false);
    let snapshot = activate(&deployment, &deployed, 2);
    assert_eq!(snapshot["groups"].as_array().unwrap().len(), 1);
    let manifest: toml::Table =
        toml::from_str(&fs::read_to_string(deployed.join("cordis.toml")).unwrap()).unwrap();
    for (instance, package) in [("store", "memory"), ("counter", "counter")] {
        let plugin = manifest["instance"][instance]["plugin"].as_str().unwrap();
        if instance == "store" {
            let resolved: toml::Table = toml::from_str(
                &fs::read_to_string(
                    deployed
                        .join("plugins")
                        .join(plugin)
                        .join("cordis-plugin.toml"),
                )
                .unwrap(),
            )
            .unwrap();
            assert_eq!(resolved["name"].as_str(), Some("kv"));
            assert_eq!(resolved["version"].as_str(), Some("0.1.0"));
            assert!(!resolved.contains_key("requires_version"));
        }
        let path = deployed
            .join("plugins")
            .join(plugin)
            .join("cordis-build.json");
        let record: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(record["package"], package);
        assert_eq!(record["cargo_target"], "shared");
        let features = record["features"].as_array().unwrap();
        assert!(features.iter().any(|feature| feature == "component"));
    }
    eprintln!(
        "AU-12 真实压缩包运行：{}",
        case.evidence_for(&project).display()
    );
    case.success();
}

/// ADR-0036：真实源印记在签名前建立，发布时在签名后的库上重新运行契约。
#[cfg(target_os = "macos")]
fn verified_project(root: &Path, project: &Path) -> PathBuf {
    let contracts = project.join("contracts/kv");
    fs::create_dir_all(contracts.join("src")).unwrap();
    fs::write(
        contracts.join("src/lib.rs"),
        include_str!("../../../plugins/kv-contract/src/lib.rs"),
    )
    .unwrap();
    fs::write(contracts.join("Cargo.toml"), "[package]\nname='kv-contract'\nversion='0.1.0'\nedition='2024'\n[lib]\ncrate-type=['cdylib']\n[dependencies]\ncordis-sdk.workspace=true\ncordis-contract.workspace=true\nkv-api.workspace=true\n").unwrap();
    let mut workspace: toml::Table =
        toml::from_str(&fs::read_to_string(project.join("Cargo.toml")).unwrap()).unwrap();
    workspace["workspace"]["members"]
        .as_array_mut()
        .unwrap()
        .push(toml::Value::String("contracts/*".into()));
    let dependency = toml::Table::from_iter([(
        "path".into(),
        toml::Value::String(
            root.join("crates/cordis-contract")
                .to_string_lossy()
                .into_owned(),
        ),
    )]);
    workspace["workspace"]["dependencies"]
        .as_table_mut()
        .unwrap()
        .insert("cordis-contract".into(), toml::Value::Table(dependency));
    fs::write(
        project.join("Cargo.toml"),
        toml::to_string(&workspace).unwrap(),
    )
    .unwrap();
    let mut configuration: toml::Table =
        toml::from_str(&fs::read_to_string(project.join("cordis.toml")).unwrap()).unwrap();
    configuration["runtime"]
        .as_table_mut()
        .unwrap()
        .insert("require_verified".into(), toml::Value::Boolean(true));
    configuration["instance"]
        .as_table_mut()
        .unwrap()
        .remove("counter");
    fs::write(
        project.join("cordis.toml"),
        toml::to_string(&configuration).unwrap(),
    )
    .unwrap();
    let build_lock = cordis_testkit::build::shared_build_lock(root).unwrap();
    let shared = cordis_testkit::build::shared_target_dir(root);
    command(
        Command::new(env!("CARGO"))
            .current_dir(project)
            .args([
                "build",
                "--release",
                "--workspace",
                "--target",
                "aarch64-apple-darwin",
                "--target-dir",
            ])
            .arg(&shared),
    );
    let directory = project.join("target/aarch64-apple-darwin/release");
    fs::create_dir_all(&directory).unwrap();
    for name in [
        "libmemory.dylib",
        "libcounter.dylib",
        "libkv_contract.dylib",
    ] {
        fs::copy(
            shared.join("aarch64-apple-darwin/release").join(name),
            directory.join(name),
        )
        .unwrap();
    }
    drop(build_lock);
    command(
        Command::new(tools().binaries.join("cordis-dev"))
            .current_dir(project)
            .arg("verify")
            .arg("--project")
            .arg(project)
            .arg("--plugin")
            .arg(directory.join("libmemory.dylib"))
            .arg("--suite")
            .arg(directory.join("libkv_contract.dylib")),
    );
    directory.join("libmemory.dylib")
}

#[cfg(target_os = "macos")]
#[test]
fn signed_archive_revalidates_and_moves_verified_libraries() {
    let case = TestGuard::for_package(Path::new(env!("CARGO_MANIFEST_DIR")), "pack-signed");
    let _tools = self::tools().for_case(&case);
    let (root, project) = project("signed");
    let project = case.track(project);
    let source = verified_project(&root, &project);
    let original = fs::read(source).unwrap();
    let tools = project.join("tools");
    fs::create_dir(&tools).unwrap();
    for name in ["cordis", "cordis-dev"] {
        fs::copy(self::tools().binaries.join(name), tools.join(name)).unwrap();
    }
    fs::copy(
        self::tools().binaries.join("cordis-host"),
        tools.join("cordis-host"),
    )
    .unwrap();
    let deployed = release(&project, &tools, true);
    let library = deployed.join("plugins/plugin-1/libmemory.dylib");
    assert_ne!(
        original,
        fs::read(&library).unwrap(),
        "hardened runtime 签名改变原始验证字节"
    );
    let snapshot = activate(&project, &deployed, 1);
    assert!(
        snapshot["libraries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|library| library["name"] == "kv" && library["verified"] == true),
        "移动后的实际 Host 验证通过"
    );
    eprintln!(
        "M16 签名、真实重验与印记移动：{}",
        case.evidence_for(&project).display()
    );
    case.success();
}

#[cfg(target_os = "macos")]
#[test]
fn application_keeps_signed_resources_and_selects_multiple_verified_roots() {
    let case = TestGuard::for_package(Path::new(env!("CARGO_MANIFEST_DIR")), "pack-app");
    let _tools = self::tools().for_case(&case);
    let (root, project) = project("app");
    let project = case.track(project);
    verified_project(&root, &project);
    let state = project.join("home/Library/Application Support/org.cordis.pack-native");
    let tools = project.join("tools");
    fs::create_dir(&tools).unwrap();
    fs::copy(self::tools().binaries.join("cordis"), tools.join("cordis")).unwrap();
    fs::copy(
        self::tools().binaries.join("cordis-host"),
        tools.join("cordis-host"),
    )
    .unwrap();
    fs::copy(
        self::tools().binaries.join("cordis-dev"),
        tools.join("cordis-dev"),
    )
    .unwrap();
    let build_lock = cordis_testkit::build::shared_build_lock(&root).unwrap();
    command(
        Command::new(self::tools().binaries.join("cordis"))
            .arg("pack")
            .arg("--project")
            .arg(&project)
            .args(["--target", "aarch64-apple-darwin", "--app"])
            .arg("--target-dir")
            .arg(cordis_testkit::build::shared_target_dir(&root))
            .arg("--runtime-dir")
            .arg(&tools),
    );
    drop(build_lock);
    let app = project.join("dist/pack-native.app");
    let launch = project.join("launch");
    fs::create_dir(&launch).unwrap();
    let snapshot = activate_at(
        &project,
        &app.join("Contents/MacOS/cordis"),
        &launch,
        &state,
        1,
    );
    assert!(
        snapshot["libraries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|library| library["name"] == "kv" && library["verified"] == true)
    );
    multiple_roots(&project, &app, &tools.join("cordis-host"));
    command(
        Command::new("/usr/bin/codesign")
            .args(["--verify", "--strict"])
            .arg(&app),
    );
    eprintln!(
        "M16 app 签名资源与多验证根：{}",
        case.evidence_for(&project).display()
    );
    case.success();
}

/// ADR-0036：先遇到另一真实 DLL 和缺席目录，再由正确根完成实际 dlopen。
#[cfg(target_os = "macos")]
fn multiple_roots(project: &Path, app: &Path, host: &Path) {
    let resources = app.join("Contents/Resources");
    let plugin = resources.join("plugins/plugin-1/libmemory.dylib");
    let receipt: Value = serde_json::from_slice(
        &fs::read(resources.join("plugins/plugin-1/libmemory.dylib.verified.json")).unwrap(),
    )
    .unwrap();
    let wrong = project.join("wrong-verified");
    fs::create_dir(&wrong).unwrap();
    fs::copy(
        project.join("target/aarch64-apple-darwin/release/libcounter.dylib"),
        wrong.join(receipt["verified_copy"].as_str().unwrap()),
    )
    .unwrap();
    let output = Command::new(host)
        .arg("--describe")
        .arg(plugin)
        .arg("--cache-dir")
        .arg(project.join("probe-cache"))
        .arg("--require-verified")
        .arg("--verified-dir")
        .arg(wrong)
        .arg("--verified-dir")
        .arg(project.join("missing-verified"))
        .arg("--verified-dir")
        .arg(resources.join(".cordis/verified"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let descriptor: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(descriptor["name"], "kv");
}

/// DOC-15 §12.2：显式发布的静态目录保留路径和实际内容。
#[test]
fn declared_static_assets_are_delivered_at_their_configuration_path() {
    let case = TestGuard::for_package(Path::new(env!("CARGO_MANIFEST_DIR")), "pack-assets");
    let lease = tools().for_case(&case);
    let root = &lease.root;
    let project = case.track(
        root.join("target/pack-tests")
            .join(format!("assets-{}", std::process::id())),
    );
    fs::create_dir_all(project.join("plugins")).unwrap();
    fs::create_dir(project.join("site")).unwrap();
    fs::copy(
        tools().binaries.join(format!(
            "{}kv_mem{}",
            std::env::consts::DLL_PREFIX,
            std::env::consts::DLL_SUFFIX
        )),
        project
            .join("plugins")
            .join(format!("libmemory{}", std::env::consts::DLL_SUFFIX)),
    )
    .unwrap();
    fs::write(
        project.join("site/index.html"),
        "<h1>Cordis release assets</h1>\n",
    )
    .unwrap();
    fs::write(project.join("cordis.toml"), format!("[pack]\nname='pack-native'\nversion='0.1.0'\nassets=['site']\n[instance.store]\nplugin='libmemory{}'\ncomponent='kv-store'\n", std::env::consts::DLL_SUFFIX)).unwrap();
    let deployed = release(&project, &tools().binaries, false);
    assert_eq!(
        fs::read_to_string(deployed.join("site/index.html")).unwrap(),
        "<h1>Cordis release assets</h1>\n"
    );
    eprintln!(
        "M16 静态发布资源：{}",
        case.evidence_for(&project).display()
    );
    case.success();
}

/// 发布隐私：脚手架原生应用和 HTTP 处理方使用默认映射，并保留用户编译参数。
#[test]
fn scaffold_http_package_remaps_build_paths_and_preserves_user_flags() {
    let case = TestGuard::for_package(Path::new(env!("CARGO_MANIFEST_DIR")), "pack-privacy-http");
    let tools = tools().for_case(&case);
    let project = case.directory("pack-tests");
    prepare_http_application(&tools, &project);
    let _build = cordis_testkit::build::shared_build_lock(&tools.root).unwrap();
    let mut pack = pack_command(&tools, &project);
    pack.env_remove("CARGO_ENCODED_RUSTFLAGS").env("RUSTFLAGS", format!("--cfg pack_user_flag --check-cfg cfg(pack_user_flag) --remap-path-prefix={}=/customer-src", project.display()));
    pack.env("CC_SHELL_ESCAPED_FLAGS", "1").env(
        "CFLAGS",
        "-DPACK_NATIVE_FLAG=7 '-DPACK_LABEL=\"two words\"'",
    );
    command(&mut pack);
    let archive = fs::read_dir(project.join("dist"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let extracted = project.join("delivered");
    tar::Archive::new(flate2::read::GzDecoder::new(
        fs::File::open(archive).unwrap(),
    ))
    .unpack(&extracted)
    .unwrap();
    let mut evidence = Vec::new();
    inspect_binaries(&extracted, &extracted, &project, &mut evidence);
    assert!(
        evidence.len() >= 7,
        "核心、宿主、app、watch、HTTP、处理方和 C 诊断插件已打包"
    );
    let deployed = fs::read_dir(&extracted)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    activate(&project, &deployed, 5);
    fs::write(
        project.join("privacy-result.json"),
        serde_json::to_vec_pretty(&evidence).unwrap(),
    )
    .unwrap();
    eprintln!("发布路径验收：{}", case.evidence_for(&project).display());
    case.success();
}

/// 生成带真实 HTTP 处理方的应用，并以编译条件验证用户参数。
fn prepare_http_application(tools: &Tools, project: &Path) {
    command(
        Command::new(tools.binaries.join("cordis-dev"))
            .arg("new")
            .arg(project)
            .arg("--sdk-path")
            .arg(tools.root.join("crates/cordis-sdk")),
    );
    command(
        Command::new(tools.binaries.join("cordis-dev"))
            .args(["new-plugin", "api", "--rust", "--http", "--project"])
            .arg(project),
    );
    fs::create_dir_all(project.join("target/debug")).unwrap();
    let http = format!(
        "{}cordis_http{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    fs::copy(
        tools.binaries.join(&http),
        project.join("target/debug").join(&http),
    )
    .unwrap();
    let mut config: toml::Value =
        toml::from_str(&fs::read_to_string(project.join("cordis.toml")).unwrap()).unwrap();
    let pack = config["pack"].as_table_mut().unwrap();
    pack.insert("name".into(), "pack-native".into());
    pack.insert("version".into(), "0.1.0".into());
    config["instance"].as_table_mut().unwrap().insert(
        "http".into(),
        toml::Value::try_from(
            serde_json::json!({"plugin":http,"component":"http","forwarder":true}),
        )
        .unwrap(),
    );
    config["instance"].as_table_mut().unwrap().insert(
        "native-diagnostic".into(),
        toml::Value::try_from(serde_json::json!({
            "plugin": format!("{}native_diagnostic{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX),
            "component": "native-diagnostic"
        })).unwrap(),
    );
    fs::write(
        project.join("cordis.toml"),
        toml::to_string_pretty(&config).unwrap(),
    )
    .unwrap();
    let source = project.join("plugins/api/src/lib.rs");
    fs::write(
        &source,
        format!(
            "#[cfg(not(pack_user_flag))]\ncompile_error!(\"用户编译参数缺席\");\n{}",
            fs::read_to_string(&source).unwrap()
        ),
    )
    .unwrap();
    prepare_native_dependency(&tools.root, project);
}

/// 路径隐私回归同时覆盖 C 的 __FILE__、调试信息和 Apple 链接器的 OSO 条目。
fn prepare_native_dependency(root: &Path, project: &Path) {
    let fixture = root.join("crates/cordis-host/tests/fixtures/c-diagnostic");
    let plugin = project.join("plugins/native-diagnostic");
    for name in [
        "Cargo.toml",
        "build.rs",
        "src/lib.rs",
        "native/diagnostic.c",
    ] {
        let destination = plugin.join(name);
        fs::create_dir_all(destination.parent().unwrap()).unwrap();
        fs::copy(fixture.join(name), destination).unwrap();
    }
    let path = project.join("Cargo.toml");
    let mut manifest: toml::Value = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    manifest.as_table_mut().unwrap().insert(
        "profile".into(),
        toml::Value::try_from(serde_json::json!({"release": {"debug": "line-tables-only"}}))
            .unwrap(),
    );
    fs::write(path, toml::to_string_pretty(&manifest).unwrap()).unwrap();
}

fn pack_command(tools: &Tools, project: &Path) -> Command {
    let target = if cfg!(target_os = "macos") {
        "aarch64-apple-darwin"
    } else {
        "x86_64-unknown-linux-gnu"
    };
    let mut command = Command::new(tools.binaries.join("cordis-dev"));
    command
        .arg("pack")
        .arg("--project")
        .arg(project)
        .args(["--target", target])
        .arg("--target-dir")
        .arg(cordis_testkit::build::shared_target_dir(&tools.root))
        .arg("--runtime-dir")
        .arg(&tools.binaries);
    command
}

fn inspect_binaries(root: &Path, directory: &Path, project: &Path, evidence: &mut Vec<Value>) {
    #[cfg(not(target_os = "macos"))]
    let _ = project;
    for entry in fs::read_dir(directory).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            inspect_binaries(root, &entry.path(), project, evidence);
            continue;
        }
        let bytes = fs::read(entry.path()).unwrap();
        if object::File::parse(bytes.as_slice()).is_err() {
            continue;
        }
        let strings = Command::new("strings").arg(entry.path()).output().unwrap();
        assert!(strings.status.success());
        let text = String::from_utf8_lossy(&strings.stdout);
        let username = Command::new("id").arg("-un").output().unwrap();
        let username = String::from_utf8(username.stdout).unwrap();
        assert!(
            !text
                .to_lowercase()
                .contains(&username.trim().to_lowercase()),
            "{}",
            entry.path().display()
        );
        assert!(
            !text.contains("/Users/") && !text.contains(&std::env::var("HOME").unwrap()),
            "{}",
            entry.path().display()
        );
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut row = serde_json::json!({"file":entry.path().strip_prefix(root).unwrap(),"strings_private_matches":0});
        #[cfg(target_os = "macos")]
        inspect_signed_library(root, &entry.path(), project, &mut row);
        evidence.push(row);
    }
}

#[cfg(target_os = "macos")]
fn inspect_signed_library(root: &Path, binary: &Path, project: &Path, row: &mut Value) {
    row["load_commands"] = inspect_load_commands(binary);
    command(
        Command::new("codesign")
            .args(["--verify", "--strict"])
            .arg(binary),
    );
    row["signature"] = "valid".into();
    if binary
        .extension()
        .is_some_and(|extension| extension == "dylib")
    {
        let deployed = fs::read_dir(root).unwrap().next().unwrap().unwrap().path();
        command(
            Command::new(deployed.join("cordis-host"))
                .arg("--describe")
                .arg(binary)
                .arg("--cache-dir")
                .arg(project.join("probe-cache")),
        );
        row["host_load"] = "passed".into();
    }
}

/// ADR-0049：检查编译期相对安装名称，记录相对条目并验证装载依赖仍为系统库。
#[cfg(target_os = "macos")]
fn inspect_load_commands(binary: &Path) -> Value {
    let output = Command::new("otool")
        .arg("-l")
        .arg(binary)
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let mut kind = "";
    let mut rows = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(value) = line.strip_prefix("cmd ") {
            kind = value;
        }
        if !matches!(
            kind,
            "LC_ID_DYLIB" | "LC_LOAD_DYLIB" | "LC_LOAD_WEAK_DYLIB" | "LC_RPATH"
        ) {
            continue;
        }
        let Some(path) = line
            .strip_prefix("name ")
            .or_else(|| line.strip_prefix("path "))
        else {
            continue;
        };
        let path = path.split(" (offset ").next().unwrap();
        let relative = path.starts_with('@');
        if kind == "LC_ID_DYLIB" {
            assert!(path.starts_with("@rpath/"), "相对动态库安装名称");
        }
        if matches!(kind, "LC_LOAD_DYLIB" | "LC_LOAD_WEAK_DYLIB") {
            assert!(
                path.starts_with("/usr/lib/") || path.starts_with("/System/Library/"),
                "装载依赖维持系统库范围"
            );
        }
        rows.push(serde_json::json!({"command":kind,"path":if relative {path} else {"system"}}));
    }
    Value::Array(rows)
}

/// 发布隐私：清单中的实际私有路径默认拒绝，显式选项保留警告并交付。
#[test]
fn private_manifest_rejects_package_and_explicit_warning_allows_delivery() {
    let case = TestGuard::for_package(
        Path::new(env!("CARGO_MANIFEST_DIR")),
        "pack-private-manifest",
    );
    let tools = tools().for_case(&case);
    let (_, directory) = project("private-manifest");
    let project = case.track(directory);
    prepare_private_manifest(&project);
    check_private_manifest(&tools, &project);
    case.success();
}

fn prepare_private_manifest(project: &Path) {
    let mut config: toml::Value =
        toml::from_str(&fs::read_to_string(project.join("cordis.toml")).unwrap()).unwrap();
    config["pack"].as_table_mut().unwrap().insert(
        "assets".into(),
        toml::Value::Array(vec!["private.toml".into()]),
    );
    fs::write(
        project.join("cordis.toml"),
        toml::to_string_pretty(&config).unwrap(),
    )
    .unwrap();
    fs::write(
        project.join("private.toml"),
        format!(
            "path={:?}\nmarker='PRIVATE-PAYLOAD-CONTENT'\n",
            std::env::var("HOME").unwrap()
        ),
    )
    .unwrap();
}

fn check_private_manifest(tools: &Tools, project: &Path) {
    let _build = cordis_testkit::build::shared_build_lock(&tools.root).unwrap();
    let rejected = pack_command(tools, project).output().unwrap();
    let error = String::from_utf8_lossy(&rejected.stderr);
    assert!(!rejected.status.success());
    assert!(
        error.contains("private.toml")
            && error.contains("HOME=1")
            && error.contains("--allow-private-paths")
    );
    assert!(!error.contains("PRIVATE-PAYLOAD-CONTENT"));
    fs::write(project.join("privacy-rejected.log"), &rejected.stderr).unwrap();
    let staging = fs::read_dir(project.join("target/pack"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::rename(staging, project.join("rejected-package")).unwrap();
    let allowed = pack_command(tools, project)
        .arg("--allow-private-paths")
        .output()
        .unwrap();
    assert!(
        allowed.status.success(),
        "{}",
        String::from_utf8_lossy(&allowed.stderr)
    );
    assert!(String::from_utf8_lossy(&allowed.stderr).contains("警告：发布路径隐私检查命中"));
    fs::write(project.join("privacy-warning.log"), &allowed.stderr).unwrap();
    assert_eq!(fs::read_dir(project.join("dist")).unwrap().count(), 1);
}
