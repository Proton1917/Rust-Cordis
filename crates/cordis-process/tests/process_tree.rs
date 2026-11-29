//! 跨平台两代进程树回收验证：
//! 子进程启动瞬间立即创建长期驻留的孙进程；停止宿主后，确认子进程与孙进程均被完整回收。

use cordis_testkit::cleanup::TestGuard;
use std::{
    fs,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

fn resolve_python() -> String {
    let output = cordis_testkit::python::command()
        .args(["-c", "import sys; print(sys.executable)"])
        .output()
        .expect("定位 Python 解释器");
    assert!(
        output.status.success(),
        "定位 Python 失败：{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    let output = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
        .output()
        .expect("调用 tasklist 查询进程存活");
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout.contains(&format!("\"{pid}\""))
}

#[tokio::test]
async fn immediate_grandchild_is_reaped_with_parent_process_group() {
    let case = TestGuard::for_package(Path::new(env!("CARGO_MANIFEST_DIR")), "process-tree");
    let dir = case.directory("tree");
    fs::create_dir_all(&dir).unwrap();

    let python = resolve_python();
    let pid_file = dir.join("pids.txt");
    let script = dir.join("spawn_grandchild.py");

    // 启动瞬间立即派生长期休眠的孙进程，把两代 PID 原子写入文件，随后保持存活直至被宿主回收。
    fs::write(
        &script,
        r#"import os, pathlib, subprocess, sys, time
pid_file = pathlib.Path(sys.argv[1])
grandchild = subprocess.Popen(
    [sys.executable, "-c", "import time; time.sleep(60)"],
    stdin=subprocess.DEVNULL,
    stdout=subprocess.DEVNULL,
    stderr=subprocess.DEVNULL,
)
tmp = pid_file.with_suffix(".tmp")
tmp.write_text(f"{os.getpid()},{grandchild.pid}\n", encoding="utf-8")
tmp.replace(pid_file)
time.sleep(60)
"#,
    )
    .unwrap();

    // 2 秒超时后 run_capture 主动终止并回收整棵进程树。
    let command = vec![
        python,
        "-u".into(),
        script.to_string_lossy().into_owned(),
        pid_file.to_string_lossy().into_owned(),
    ];
    let result =
        cordis_process::run_capture(&command, &dir, Duration::from_secs(2), 64 * 1024).await;
    assert!(result.is_err(), "长期驻留子进程应在截止时间被终止");

    let text = fs::read_to_string(&pid_file).expect("子进程应在启动后立即写出两代 PID");
    let parts: Vec<u32> = text
        .trim()
        .split(',')
        .map(|s| s.parse::<u32>().expect("解析 PID"))
        .collect();
    assert_eq!(parts.len(), 2, "应记录子进程与孙进程两个 PID：{text}");
    let (child_pid, grandchild_pid) = (parts[0], parts[1]);

    // 给操作系统短窗口完成内核进程表收割，确认两代进程全部退出无残留。
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if !process_alive(child_pid) && !process_alive(grandchild_pid) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !process_alive(child_pid),
        "子进程 {child_pid} 在宿主终止后仍存活"
    );
    assert!(
        !process_alive(grandchild_pid),
        "孙进程 {grandchild_pid} 在宿主终止后仍存活（逃出进程组 / Job Object）"
    );

    case.success();
}
