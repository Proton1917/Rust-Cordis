//! 示例与全部 9 份公开 WIT 跨语言代码生成端到端验证：
//! - Part A: 对工作区全部 9 份根 WIT 包执行 `cordis-dev idl gen`（`rust` / `python-sdk` / `ts-sdk`），
//!   逐一检查非空输出、Rust `#[cordis_sdk::interface`、TS `bindRuntime` + `export`，并用 `python -m py_compile` 校验全部 9 份 Python 绑定语法。
//! - Part B: 真实装配并运行 `examples/native/cordis.toml`（`cordis` + `cordis-host` + `kv-file` + `counter` + `console-log`），
//!   轮询 `cordis status` 确认所有声明实例进入 `active`，发送 `SIGTERM` 并断言退出码为 0。
//! - Part C: 用 `node --check` 逐一验证 `examples/web` 的 5 个 JS/MJS 模块源码语法。

use cordis_testkit::{
    build::{shared_build_lock, shared_target_dir, snapshot_artifacts},
    cleanup::TestGuard,
};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const WIT_PACKAGES: &[(&str, &str)] = &[
    ("kv", "plugins/kv-api/kv.wit"),
    ("stream", "plugins/stream-api/wit/stream.wit"),
    ("http", "plugins/http-api/wit/http.wit"),
    ("secrets", "plugins/secrets-api/wit/secrets.wit"),
    ("installer", "plugins/installer-api/wit/installer.wit"),
    ("mcp", "plugins/mcp-api/wit/mcp.wit"),
    ("jobs", "interfaces/jobs/jobs.wit"),
    ("llm", "interfaces/llm/llm.wit"),
    ("storage", "interfaces/storage/storage.wit"),
];

const WEB_MODULES: &[&str] = &[
    "examples/web/build.mjs",
    "examples/web/source/web-ui/dashboard.js",
    "examples/web/source/web-ui/notes.js",
    "examples/web/source/web-ui/panel.js",
    "examples/web/source/web-ui/theme.js",
];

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

fn build_artifacts(root: &Path, guard: &TestGuard, log_dir: &Path) -> PathBuf {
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
                "-p",
                "cordis-host",
                "-p",
                "kv-file",
                "-p",
                "counter",
                "-p",
                "console-log",
                "--target-dir",
            ])
            .arg(&target_dir),
        &log_dir.join("build-artifacts.log"),
    );
    let cordis_bin = exe_name("cordis");
    let cordis_dev_bin = exe_name("cordis-dev");
    let host_bin = exe_name("cordis-host");
    let kv_lib = lib_name("kv_file");
    let counter_lib = lib_name("counter");
    let console_lib = lib_name("console_log");
    snapshot_artifacts(
        guard,
        "examples-bindings-bins",
        "debug",
        &[
            &cordis_bin,
            &cordis_dev_bin,
            &host_bin,
            &kv_lib,
            &counter_lib,
            &console_lib,
        ],
    )
    .expect("快照示例与绑定产物")
}

struct RunningCore(Option<Child>);

impl RunningCore {
    fn spawn(cordis_bin: &Path, work: &Path) -> Self {
        let stdout_log = fs::File::create(work.join("core.stdout.log")).unwrap();
        let stderr_log = fs::File::create(work.join("core.stderr.log")).unwrap();
        let child = Command::new(cordis_bin)
            .current_dir(work)
            .args(["run", "--config", "cordis.toml"])
            .stdin(Stdio::null())
            .stdout(stdout_log)
            .stderr(stderr_log)
            .spawn()
            .expect("启动 examples/native 核心");
        Self(Some(child))
    }

    fn pid(&self) -> u32 {
        self.0.as_ref().expect("核心仍在运行").id()
    }

    fn ensure_alive(&mut self, work: &Path) {
        if let Some(status) = self.0.as_mut().unwrap().try_wait().unwrap() {
            panic!(
                "cordis 提前退出 ({status})\nstdout:\n{}\nstderr:\n{}",
                fs::read_to_string(work.join("core.stdout.log")).unwrap_or_default(),
                fs::read_to_string(work.join("core.stderr.log")).unwrap_or_default(),
            );
        }
    }

    fn terminate_and_assert_clean(&mut self, work: &Path) {
        let child = self.0.as_mut().expect("核心仍在运行");
        let pid = child.id();
        #[cfg(unix)]
        {
            let status = Command::new("/bin/kill")
                .args(["-TERM", &pid.to_string()])
                .status()
                .expect("向 cordis 发送 SIGTERM");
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
                    "cordis 收到 SIGTERM 后未以 0 退出 ({exit})\nstdout:\n{}\nstderr:\n{}",
                    fs::read_to_string(work.join("core.stdout.log")).unwrap_or_default(),
                    fs::read_to_string(work.join("core.stderr.log")).unwrap_or_default(),
                );
                return;
            }
            assert!(
                Instant::now() < deadline,
                "等待 cordis 有序退出超时\nstderr:\n{}",
                fs::read_to_string(work.join("core.stderr.log")).unwrap_or_default(),
            );
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for RunningCore {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0
            && child.try_wait().ok().flatten().is_none()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[test]
fn examples_and_all_wit_bindings_build_and_verify() {
    let root = workspace_root();
    let case = TestGuard::for_package(
        Path::new(env!("CARGO_MANIFEST_DIR")),
        "examples-and-bindings-e2e",
    );
    let work = case.directory("examples-and-bindings-e2e");
    let idl_dir = work.join("idl");
    let native_dir = work.join("native-example");
    fs::create_dir_all(&idl_dir).unwrap();
    fs::create_dir_all(native_dir.join("plugins")).unwrap();

    let bins = build_artifacts(&root, &case, &work);
    let cordis_dev_bin = bins.join(exe_name("cordis-dev"));

    // Part A: 全部 9 份公开 WIT 包三语言代码生成与校验
    let mut py_files = Vec::with_capacity(WIT_PACKAGES.len());
    for (name, rel_path) in WIT_PACKAGES {
        let wit_path = root.join(rel_path);
        assert!(wit_path.is_file(), "缺少 WIT 文件：{}", wit_path.display());
        let wit_input = match wit_path.parent() {
            Some(dir) if dir.join("deps").is_dir() => dir.to_path_buf(),
            _ => wit_path.clone(),
        };

        let rust_out = idl_dir.join(format!("{name}.rs"));
        let py_out = idl_dir.join(format!("{name}.py"));
        let ts_out = idl_dir.join(format!("{name}.ts"));

        run_checked(
            Command::new(&cordis_dev_bin)
                .current_dir(&root)
                .args(["idl", "gen"])
                .arg(&wit_input)
                .args(["--lang", "rust", "--output"])
                .arg(&rust_out),
            &idl_dir.join(format!("{name}-rust.log")),
        );
        run_checked(
            Command::new(&cordis_dev_bin)
                .current_dir(&root)
                .args(["idl", "gen"])
                .arg(&wit_input)
                .args(["--lang", "python-sdk", "--output"])
                .arg(&py_out),
            &idl_dir.join(format!("{name}-python.log")),
        );
        run_checked(
            Command::new(&cordis_dev_bin)
                .current_dir(&root)
                .args(["idl", "gen"])
                .arg(&wit_input)
                .args(["--lang", "ts-sdk", "--output"])
                .arg(&ts_out),
            &idl_dir.join(format!("{name}-ts.log")),
        );

        let rust_src = fs::read_to_string(&rust_out).expect("读取生成 Rust 绑定");
        assert!(!rust_src.trim().is_empty(), "{name} Rust 绑定输出为空");
        assert!(
            rust_src.contains("#[cordis_sdk::interface"),
            "{name} Rust 绑定缺少 `#[cordis_sdk::interface`"
        );

        let py_src = fs::read_to_string(&py_out).expect("读取生成 Python 绑定");
        assert!(!py_src.trim().is_empty(), "{name} Python 绑定输出为空");
        py_files.push(py_out);

        let ts_src = fs::read_to_string(&ts_out).expect("读取生成 TS 绑定");
        assert!(!ts_src.trim().is_empty(), "{name} TS 绑定输出为空");
        assert!(
            ts_src.contains("bindRuntime") && ts_src.contains("export"),
            "{name} TS 绑定缺少 `bindRuntime` 或 `export`"
        );
    }

    assert_eq!(py_files.len(), 9);
    let mut py_compile = cordis_testkit::python::command();
    py_compile.current_dir(&idl_dir).args(["-m", "py_compile"]);
    for py_file in &py_files {
        py_compile.arg(py_file);
    }
    run_checked(&mut py_compile, &idl_dir.join("py-compile.log"));

    // Part B: 真实运行 examples/native/cordis.toml
    let native_config_src = root.join("examples/native/cordis.toml");
    let native_config_text = fs::read_to_string(&native_config_src).unwrap();
    let parsed_toml: toml::Value = toml::from_str(&native_config_text).unwrap();
    let expected_instances: Vec<String> = parsed_toml
        .get("instance")
        .and_then(toml::Value::as_table)
        .expect("examples/native/cordis.toml 应包含 [instance.*]")
        .keys()
        .cloned()
        .collect();
    assert!(
        expected_instances.len() >= 3
            && expected_instances.iter().any(|name| name == "console")
            && expected_instances.iter().any(|name| name == "store")
            && expected_instances.iter().any(|name| name == "counter"),
        "examples/native 实例集合异常：{expected_instances:?}"
    );

    fs::copy(&native_config_src, native_dir.join("cordis.toml")).unwrap();
    let cordis_bin_name = exe_name("cordis");
    let host_bin_name = exe_name("cordis-host");
    fs::copy(
        bins.join(&cordis_bin_name),
        native_dir.join(&cordis_bin_name),
    )
    .unwrap();
    fs::copy(bins.join(&host_bin_name), native_dir.join(&host_bin_name)).unwrap();
    for stem in ["kv_file", "counter", "console_log"] {
        let filename = lib_name(stem);
        fs::copy(
            bins.join(&filename),
            native_dir.join("plugins").join(&filename),
        )
        .unwrap();
    }

    let native_cordis = native_dir.join(&cordis_bin_name);
    let mut core = RunningCore::spawn(&native_cordis, &native_dir);
    let expected_pid = core.pid();

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut last_status_output = String::new();
    let all_active = loop {
        core.ensure_alive(&native_dir);
        let output = Command::new(&native_cordis)
            .current_dir(&native_dir)
            .args(["status", "--config", "cordis.toml"])
            .output()
            .expect("执行 cordis status");
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout).into_owned();
            if let Ok(snap) = serde_json::from_str::<Value>(&text)
                && snap["pid"].as_u64() == Some(u64::from(expected_pid))
                && let Some(instances) = snap["instances"].as_array()
            {
                let ready = expected_instances.iter().all(|name| {
                    instances.iter().any(|item| {
                        item["name"].as_str() == Some(name.as_str())
                            && item["state"].as_str() == Some("active")
                    })
                });
                last_status_output = text;
                if ready {
                    break true;
                }
            }
        } else {
            last_status_output = String::from_utf8_lossy(&output.stderr).into_owned();
        }
        if Instant::now() >= deadline {
            break false;
        }
        thread::sleep(Duration::from_millis(100));
    };
    assert!(
        all_active,
        "examples/native 实例未全部进入 active：{expected_instances:?}\n最后 status:\n{last_status_output}\nstderr:\n{}",
        fs::read_to_string(native_dir.join("core.stderr.log")).unwrap_or_default()
    );
    fs::write(native_dir.join("native-status.json"), &last_status_output).unwrap();

    // 让 counter 至少执行一个周期，再以 SIGTERM 优雅退出并断言退出码 0
    thread::sleep(Duration::from_millis(250));
    core.terminate_and_assert_clean(&native_dir);

    // Part C: examples/web 源码模块语法校验
    for (idx, rel_path) in WEB_MODULES.iter().enumerate() {
        let full_path = root.join(rel_path);
        assert!(
            full_path.is_file(),
            "缺少 web 模块：{}",
            full_path.display()
        );
        run_checked(
            Command::new("node")
                .current_dir(&root)
                .arg("--check")
                .arg(&full_path),
            &work.join(format!("web-node-check-{idx}.log")),
        );
    }

    println!(
        "CORDIS_WITNESS\t{{\"witness\":\"examples_and_bindings\",\"wit_packages_checked\":9,\"native_example_ok\":true,\"web_modules_ok\":true}}"
    );
    case.success();
}
