//! 真实进程端到端测试的公共脚手架：构建产物、启动核心、轮询运行快照与控制插件应答。

use crate::cleanup::TestGuard;
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub fn exe_name(stem: &str) -> String {
    format!("{stem}{}", std::env::consts::EXE_SUFFIX)
}

pub fn lib_name(stem: &str) -> String {
    format!(
        "{}{stem}{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    )
}

/// 当前测试解释器的绝对路径，供生成的插件清单直接引用。
pub fn python_executable() -> String {
    let output = crate::python::command()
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

/// 运行命令并把合并输出写入日志，失败时 panic，成功返回标准输出。
pub fn run_checked(command: &mut Command, log_path: &Path) -> String {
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

/// 持共享构建锁编译 `cordis`、`cordis-host` 与额外包，并复制 `artifacts` 到本用例目录。
/// `artifacts` 为文件名（库名用 [`lib_name`]）；`cordis` 与 `cordis-host` 总会被复制。
pub fn build(
    workspace: &Path,
    guard: &TestGuard,
    label: &str,
    packages: &[&str],
    artifacts: &[&str],
) -> PathBuf {
    let _lock = crate::build::shared_build_lock(workspace).expect("获取共享编译锁");
    let mut command = Command::new(env!("CARGO"));
    command.current_dir(workspace).args([
        "build",
        "--locked",
        "-p",
        "cordis-runtime",
        "-p",
        "cordis-host",
    ]);
    for package in packages {
        command.args(["-p", package]);
    }
    let output = command
        .arg("--target-dir")
        .arg(crate::build::shared_target_dir(workspace))
        .output()
        .expect("启动 cargo build");
    assert!(
        output.status.success(),
        "构建失败：\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let cordis = exe_name("cordis");
    let host = exe_name("cordis-host");
    let names: Vec<&str> = [cordis.as_str(), host.as_str()]
        .into_iter()
        .chain(artifacts.iter().copied())
        .collect();
    crate::build::snapshot_artifacts(guard, label, "debug", &names).expect("复制测试产物")
}

/// 每 20 ms 轮询一次，直到 `op` 返回值；超时 panic。
pub fn until<T>(description: &str, timeout: Duration, mut op: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = op() {
            return value;
        }
        assert!(Instant::now() < deadline, "超时：{description}");
        thread::sleep(Duration::from_millis(20));
    }
}

/// 读取核心发布的 `state/status.json`，文件缺失或写到一半时返回 None。
pub fn read_status(work: &Path) -> Option<Value> {
    fs::read(work.join("state/status.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

pub fn wait_active(work: &Path, name: &str) {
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

/// 文件信箱协议：把命令原子写入 `cmd/<instance>/<seq>.json`，等待 `res/<instance>/<seq>.json`。
pub fn send_op(work: &Path, instance: &str, seq: u64, payload: Value) -> Value {
    let cmd_dir = work.join("cmd").join(instance);
    let res_dir = work.join("res").join(instance);
    fs::create_dir_all(&cmd_dir).unwrap();
    fs::create_dir_all(&res_dir).unwrap();
    let file_name = format!("{seq:04}.json");
    let tmp_path = cmd_dir.join(format!("{seq:04}.tmp"));
    fs::write(&tmp_path, serde_json::to_vec(&payload).unwrap()).unwrap();
    fs::rename(&tmp_path, cmd_dir.join(&file_name)).unwrap();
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

/// 一个以 `work` 为工作目录、读取 `work/cordis.toml` 的核心进程；析构时强制结束。
pub struct Core {
    child: Option<Child>,
    logs: PathBuf,
}

impl Core {
    /// 启动核心但不等待，输出写入 `work/<log_stem>.stdout.log` 与 `.stderr.log`。
    pub fn start(core_bin: &Path, work: &Path, log_stem: &str) -> Self {
        let stdout = fs::File::create(work.join(format!("{log_stem}.stdout.log"))).unwrap();
        let stderr = fs::File::create(work.join(format!("{log_stem}.stderr.log"))).unwrap();
        let child = Command::new(core_bin)
            .current_dir(work)
            .args(["run", "--config"])
            .arg(work.join("cordis.toml"))
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .expect("启动 cordis 核心");
        Self {
            child: Some(child),
            logs: work.join(format!("{log_stem}.stderr.log")),
        }
    }

    /// 启动核心并等到它发布带有自身 PID 的运行快照。
    pub fn spawn(core_bin: &Path, work: &Path, log_stem: &str) -> Self {
        let mut core = Self::start(core_bin, work, log_stem);
        let pid = core.pid();
        until(
            "等待核心发布运行快照",
            Duration::from_secs(30),
            || {
                core.ensure_alive();
                (read_status(work)?["pid"] == pid).then_some(())
            },
        );
        core
    }

    pub fn pid(&self) -> u32 {
        self.child.as_ref().expect("核心仍在运行").id()
    }

    pub fn ensure_alive(&mut self) {
        if let Some(status) = self.child.as_mut().unwrap().try_wait().unwrap() {
            panic!("核心提前退出 ({status})\nstderr:\n{}", self.stderr());
        }
    }

    /// 发送 SIGTERM（Windows 直接结束进程）并要求有序退出。
    pub fn terminate(&mut self) {
        let child = self.child.as_mut().expect("核心仍在运行");
        #[cfg(unix)]
        {
            let status = Command::new("/bin/kill")
                .args(["-TERM", &child.id().to_string()])
                .status()
                .expect("向核心发送 SIGTERM");
            assert!(status.success(), "发送 SIGTERM 失败：{status}");
        }
        #[cfg(not(unix))]
        let _ = child.kill();
        self.wait_exit();
    }

    /// 等待核心自行退出（例如收到管理接口的停机请求），要求退出码为 0。
    pub fn wait_exit(&mut self) {
        let mut child = self.child.take().expect("核心仍在运行");
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(
                    status.success(),
                    "核心退出异常 ({status})\nstderr:\n{}",
                    self.stderr()
                );
                return;
            }
            assert!(
                Instant::now() < deadline,
                "等待核心退出超时\nstderr:\n{}",
                self.stderr()
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn stderr(&self) -> String {
        fs::read_to_string(&self.logs).unwrap_or_default()
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child
            && child.try_wait().ok().flatten().is_none()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
