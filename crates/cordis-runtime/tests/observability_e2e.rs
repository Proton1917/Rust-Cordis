//! 真实 `cordis` + `cordis-host` + `console-log` (`cordis.log@1.0`) + Python UP/1 插件端到端测试：
//! 验证级别过滤、多行日志格式化、stderr 与 UP/1 协议 stdout 隔离，
//! 以及通过 `cordis.manage@2.0::remove("console-log")` 移除后订阅效应被撤回、不再输出日志。

use cordis_testkit::cleanup::TestGuard;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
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
            "console-log",
            "--target-dir",
        ])
        .arg(&target_dir)
        .output()
        .expect("构建 observability E2E 产物");
    assert!(
        output.status.success(),
        "构建失败：\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let console_lib = lib_name("console_log");
    cordis_testkit::build::snapshot_artifacts(
        guard,
        "observability-bins",
        "debug",
        &["cordis", "cordis-host", &console_lib],
    )
    .unwrap()
}

#[tokio::test]
async fn console_log_filters_formats_isolates_stderr_and_stops_after_removal() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let case = TestGuard::for_package(Path::new(env!("CARGO_MANIFEST_DIR")), "observability-e2e");
    let work = case.directory("observability-e2e");
    fs::create_dir_all(work.join("plugins")).unwrap();

    let bins = build_artifacts(&root, &case);
    let python_exe = resolve_python();
    let sdk_dir = root.join("sdks/python").canonicalize().unwrap();

    let console_lib = lib_name("console_log");
    fs::copy(
        bins.join(&console_lib),
        work.join("plugins").join(&console_lib),
    )
    .unwrap();

    let batch1_marker = work.join("batch1-emitted.txt");
    let remove_trigger = work.join("trigger-remove.txt");
    let report_path = work.join("obs-report.json");

    let emitter_dir = work.join("plugins/emitter");
    fs::create_dir_all(&emitter_dir).unwrap();
    fs::write(
        emitter_dir.join("cordis-plugin.toml"),
        format!(
            "name = \"emitter\"\nversion = \"0.1.0\"\nsocket = \"process\"\nprotocol = 1\ncommand = [{}, \"-u\", \"main.py\"]\n",
            serde_json::to_string(&python_exe).unwrap()
        ),
    )
    .unwrap();

    let script = format!(
        r#"import asyncio, json, pathlib, sys
sys.path.insert(0, {sdk})
from cordis_sdk import Component, run
import cordis_sdk.wit as wit

BATCH1 = pathlib.Path({batch1})
TRIGGER = pathlib.Path({trigger})
REPORT = pathlib.Path({report})

async def wait_instance(runtime, name, expect_present):
    for _ in range(400):
        snap = await runtime.invoke("cordis.runtime@1.3", "snapshot", [])
        found = next((item for item in snap["instances"] if item["name"] == name), None)
        if expect_present and found is not None and found.get("state") == "active":
            return snap
        if not expect_present and found is None:
            return snap
        await asyncio.sleep(0.025)
    raise RuntimeError(f"timeout waiting for {{name}} present={{expect_present}}")

async def driver(ctx):
    runtime = await ctx.get("cordis.runtime@1.3", wit)
    manage = await ctx.get("cordis.manage@2.0", wit)
    try:
        # 1. 确定等待 console-log 激活并完成 cordis.log@1.0 订阅登记。
        snap_before = await wait_instance(runtime, "console-log", True)

        # 2. 发送不同等级与多行日志：console-log 配置为 level=1 (warn)，
        #    debug(3) 与 info(2) 应被过滤，warn(1) 与多行 error(0) 应渲染到 stderr。
        await ctx.log("FILTERED_DEBUG_SENTINEL", level=3)
        await ctx.log("FILTERED_INFO_SENTINEL", level=2)
        await ctx.log("OBSERVED_WARN_SENTINEL", level=1)
        await ctx.log("MULTILINE_HEAD_SENTINEL\nMULTILINE_TAIL_SENTINEL", level=0)

        # 验证日志输出不会污染 UP/1 stdout 协议通道：紧接着的 RPC 调用仍正常返回。
        snap_mid = await runtime.invoke("cordis.runtime@1.3", "snapshot", [])

        BATCH1.write_text("ready\n", encoding="utf-8")
        while not TRIGGER.exists():
            await asyncio.sleep(0.025)

        # 3. 通过 cordis.manage@2.0 移除 console-log，并等待批次落定与实例退出。
        ticket = await manage.invoke("cordis.manage@2.0", "remove", ["console-log"])
        outcome = None
        for _ in range(400):
            outcome = await manage.invoke("cordis.manage@2.0", "result", [ticket["id"]])
            if outcome and outcome.get("state") != "pending":
                break
            await asyncio.sleep(0.025)
        snap_after = await wait_instance(runtime, "console-log", False)

        # 4. console-log 移除后发射最高等级（error=0）哨兵日志，验证订阅效应已被撤回。
        await ctx.log("AFTER_REMOVE_SILENT_SENTINEL", level=0)
        snap_final = await runtime.invoke("cordis.runtime@1.3", "snapshot", [])
        await asyncio.sleep(0.15)

        payload = {{
            "before_instances": sorted(item["name"] for item in snap_before["instances"]),
            "mid_rpc_ok": len(snap_mid["instances"]) >= 2,
            "remove_outcome": outcome,
            "after_instances": sorted(item["name"] for item in snap_after["instances"]),
            "final_rpc_ok": len(snap_final["instances"]) >= 1,
        }}
        tmp = REPORT.with_suffix(".tmp")
        tmp.write_text(json.dumps(payload, ensure_ascii=False), encoding="utf-8")
        tmp.replace(REPORT)

        await manage.invoke("cordis.manage@2.0", "shutdown", [])
    finally:
        runtime.close()
        manage.close()

async def apply(ctx, config):
    await ctx.task(lambda: driver(ctx), "observability-driver")

run(
    "emitter",
    [
        Component(
            name="emitter",
            inject={{"cordis.runtime@1.3": True, "cordis.manage@2.0": True}},
            apply=apply,
        )
    ],
    version="0.1.0",
)
"#,
        sdk = serde_json::to_string(&sdk_dir.to_string_lossy().into_owned()).unwrap(),
        batch1 = serde_json::to_string(&batch1_marker.to_string_lossy().into_owned()).unwrap(),
        trigger = serde_json::to_string(&remove_trigger.to_string_lossy().into_owned()).unwrap(),
        report = serde_json::to_string(&report_path.to_string_lossy().into_owned()).unwrap(),
    );
    fs::write(emitter_dir.join("main.py"), script).unwrap();

    // 第二个静默实例：验证 per-instance override（levels.quiet = 2）与默认阈值（level = 1）协同生效。
    let quiet_dir = work.join("plugins/quiet");
    fs::create_dir_all(&quiet_dir).unwrap();
    fs::write(
        quiet_dir.join("cordis-plugin.toml"),
        format!(
            "name = \"quiet\"\nversion = \"0.1.0\"\nsocket = \"process\"\nprotocol = 1\ncommand = [{}, \"-u\", \"main.py\"]\n",
            serde_json::to_string(&python_exe).unwrap()
        ),
    )
    .unwrap();
    let quiet_script = format!(
        r#"import asyncio, sys
sys.path.insert(0, {sdk})
from cordis_sdk import Component, run
import cordis_sdk.wit as wit

async def driver(ctx):
    runtime = await ctx.get("cordis.runtime@1.3", wit)
    try:
        for _ in range(400):
            snap = await runtime.invoke("cordis.runtime@1.3", "snapshot", [])
            found = next((item for item in snap["instances"] if item["name"] == "console-log"), None)
            if found is not None and found.get("state") == "active":
                break
            await asyncio.sleep(0.025)
        await ctx.log("OVERRIDE_INFO_OBSERVED", level=2)
        await ctx.log("OVERRIDE_DEBUG_FILTERED", level=3)
    finally:
        runtime.close()

async def apply(ctx, config):
    await ctx.task(lambda: driver(ctx), "quiet-driver")

run(
    "quiet",
    [Component(name="quiet", inject={{"cordis.runtime@1.3": True}}, apply=apply)],
    version="0.1.0",
)
"#,
        sdk = serde_json::to_string(&sdk_dir.to_string_lossy().into_owned()).unwrap(),
    );
    fs::write(quiet_dir.join("main.py"), quiet_script).unwrap();

    let cordis_toml = format!(
        "format_version = 2\n\
         requires_core = \">=0.1.10,<0.2.0\"\n\n\
         [runtime]\n\
         plugin_dir = \".cordis/plugins\"\n\
         source_dirs = [\"plugins\"]\n\
         invoke_timeout_ms = 20000\n\
         checkpoint_ms = 0\n\n\
         [instance.console-log]\n\
         plugin = {console}\n\
         component = \"console\"\n\
         config = {{ level = 1, colors = false, show_time = \"\", levels = {{ quiet = 2 }} }}\n\n\
         [instance.emitter]\n\
         plugin = \"emitter\"\n\
         component = \"emitter\"\n\
         grants = {{ \"cordis.manage@2\" = [\"remove\", \"shutdown\"] }}\n\n\
         [instance.quiet]\n\
         plugin = \"quiet\"\n\
         component = \"quiet\"\n",
        console = serde_json::to_string(&console_lib).unwrap(),
    );
    fs::write(work.join("cordis.toml"), cordis_toml).unwrap();

    let core_bin = bins.join(exe_name("cordis"));
    let stdout_log_path = work.join("core.stdout.log");
    let stderr_log_path = work.join("core.stderr.log");
    let stdout_log = fs::File::create(&stdout_log_path).unwrap();
    let stderr_log = fs::File::create(&stderr_log_path).unwrap();
    let mut running = Running(Some(
        Command::new(&core_bin)
            .current_dir(&work)
            .arg("run")
            .stdin(Stdio::null())
            .stdout(stdout_log)
            .stderr(stderr_log)
            .spawn()
            .expect("启动 cordis 核心"),
    ));

    // 等待第一批日志发出并真正落入 core.stderr.log 后再触发移除 console-log。
    let batch1_deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = running.0.as_mut().unwrap().try_wait().unwrap() {
            panic!(
                "cordis 在第一批日志确认前退出：{status}\nstderr:\n{}",
                fs::read_to_string(&stderr_log_path).unwrap_or_default()
            );
        }
        let stderr_now = fs::read_to_string(&stderr_log_path).unwrap_or_default();
        if batch1_marker.is_file()
            && stderr_now.contains("OBSERVED_WARN_SENTINEL")
            && stderr_now.contains("MULTILINE_TAIL_SENTINEL")
            && stderr_now.contains("OVERRIDE_INFO_OBSERVED")
        {
            break;
        }
        assert!(
            Instant::now() < batch1_deadline,
            "等待第一批日志渲染至 stderr 超时\nstderr:\n{stderr_now}"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // 通知 emitter 移除 console-log 并发射移除后哨兵日志。
    fs::write(&remove_trigger, "remove\n").unwrap();

    let report_deadline = Instant::now() + Duration::from_secs(30);
    while !report_path.is_file() {
        if let Some(status) = running.0.as_mut().unwrap().try_wait().unwrap() {
            panic!(
                "cordis 在报告生成前退出：{status}\nstderr:\n{}",
                fs::read_to_string(&stderr_log_path).unwrap_or_default()
            );
        }
        assert!(
            Instant::now() < report_deadline,
            "等待 observability 报告超时\nstderr:\n{}",
            fs::read_to_string(&stderr_log_path).unwrap_or_default()
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    running.finish(&work);

    let report: Value = serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    let stdout_text = fs::read_to_string(&stdout_log_path).unwrap();
    let stderr_text = fs::read_to_string(&stderr_log_path).unwrap();

    assert_eq!(report["mid_rpc_ok"], true, "{report}");
    assert_eq!(report["final_rpc_ok"], true, "{report}");
    let remove_state = report["remove_outcome"]["state"].as_str().unwrap();
    assert!(
        matches!(remove_state, "succeeded" | "committed_with_cleanup"),
        "移除 console-log 失败：{report}"
    );
    assert!(
        !report["after_instances"]
            .as_array()
            .unwrap()
            .iter()
            .any(|name| name == "console-log"),
        "console-log 应已从实例列表移除：{report}"
    );

    // (a) 过滤与多行格式化验证
    let filtered_out = !stderr_text.contains("FILTERED_DEBUG_SENTINEL")
        && !stderr_text.contains("FILTERED_INFO_SENTINEL")
        && !stderr_text.contains("OVERRIDE_DEBUG_FILTERED");
    assert!(
        filtered_out,
        "低于阈值的日志不应出现在 stderr：\n{stderr_text}"
    );
    assert!(
        stderr_text.contains("[W] emitter OBSERVED_WARN_SENTINEL"),
        "warn 日志未按格式出现在 stderr：\n{stderr_text}"
    );
    assert!(
        stderr_text.contains("[I] quiet OVERRIDE_INFO_OBSERVED"),
        "按实例覆盖的 info 日志未出现在 stderr：\n{stderr_text}"
    );

    let multiline_head = stderr_text.contains("[E] emitter MULTILINE_HEAD_SENTINEL");
    let multiline_tail = stderr_text.lines().any(|line| {
        line.ends_with("    MULTILINE_TAIL_SENTINEL")
            && !line.contains("[E] emitter MULTILINE_TAIL")
    });
    let multiline_observed = multiline_head && multiline_tail;
    assert!(
        multiline_observed,
        "多行日志应保留首行标签并缩进续行：\n{stderr_text}"
    );

    // (b) stdout 隔离验证：核心与插件 UP/1 协议 stdout 无任何日志污染
    assert!(
        stdout_text.trim().is_empty(),
        "stdout 不应出现任何日志输出：{stdout_text:?}"
    );

    // (c) 移除 console-log 后订阅效应被撤回，后续哨兵日志完全静默
    let after_remove_silent = !stderr_text.contains("AFTER_REMOVE_SILENT_SENTINEL");
    assert!(
        after_remove_silent,
        "移除 console-log 后不应再收到后续日志：\n{stderr_text}"
    );

    let witness = json!({
        "witness": "observability",
        "filtered_out": filtered_out,
        "multiline_observed": multiline_observed,
        "after_remove_silent": after_remove_silent,
    });
    println!("CORDIS_WITNESS\t{witness}");
    case.success();
}
