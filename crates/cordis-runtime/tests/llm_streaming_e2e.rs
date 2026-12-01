//! 真实 `cordis` + `cordis-host` + `cordis-llm-mock` (`cordis.llm@1.0`) + Python UP/1 消费插件端到端测试：
//! 验证 `complete` 与 `stream_complete`（经 `cordis.byte-stream@1.0` 拉取）在含 `max_tokens` 截断下完全一致，
//! 验证非法块长拒绝、提前取消释放流资源后无句柄泄漏，以及核心有序退出。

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
            "cordis-llm-mock",
            "--target-dir",
        ])
        .arg(&target_dir)
        .output()
        .expect("构建 LLM E2E 产物");
    assert!(
        output.status.success(),
        "构建失败：\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let llm_lib = lib_name("cordis_llm_mock");
    cordis_testkit::build::snapshot_artifacts(
        guard,
        "llm-streaming-bins",
        "debug",
        &["cordis", "cordis-host", &llm_lib],
    )
    .unwrap()
}

#[tokio::test]
async fn llm_complete_and_stream_complete_match_and_release_cancelled_streams() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let case = TestGuard::for_package(Path::new(env!("CARGO_MANIFEST_DIR")), "llm-streaming-e2e");
    let work = case.directory("llm-streaming-e2e");
    fs::create_dir_all(work.join("plugins")).unwrap();

    let bins = build_artifacts(&root, &case);
    let python_exe = resolve_python();
    let sdk_dir = root.join("sdks/python").canonicalize().unwrap();

    let llm_lib = lib_name("cordis_llm_mock");
    fs::copy(bins.join(&llm_lib), work.join("plugins").join(&llm_lib)).unwrap();

    let report_path = work.join("llm-report.json");
    let consumer_dir = work.join("plugins/llm-consumer");
    fs::create_dir_all(&consumer_dir).unwrap();
    fs::write(
        consumer_dir.join("cordis-plugin.toml"),
        format!(
            "name = \"llm-consumer\"\nversion = \"0.1.0\"\nsocket = \"process\"\nprotocol = 1\ncommand = [{}, \"-u\", \"main.py\"]\n",
            serde_json::to_string(&python_exe).unwrap()
        ),
    )
    .unwrap();

    let script = format!(
        r#"import asyncio, gc, json, pathlib, sys
sys.path.insert(0, {sdk})
from cordis_sdk import Component, CordisError, run
import cordis_sdk.wit as wit

REPORT = pathlib.Path({report})

async def read_all_stream(ctx, llm, request, max_bytes=16):
    stream_tag = await llm.invoke("cordis.llm@1.0", "stream_complete", [request])
    stream = ctx.import_resource(stream_tag, "cordis.byte-stream@1.0", wit)
    raw_chunks = []
    try:
        while True:
            chunk = await stream.invoke("cordis.byte-stream@1.0", "read", [max_bytes])
            if chunk is None:
                break
            if not isinstance(chunk, (bytes, bytearray)) or len(chunk) == 0 or len(chunk) > max_bytes:
                raise RuntimeError(f"unexpected stream chunk: {{chunk!r}}")
            raw_chunks.append(bytes(chunk))
    finally:
        stream.close()
    raw = b"".join(raw_chunks).decode("utf-8")
    lines = [json.loads(line) for line in raw.splitlines() if line.strip()]
    text = "".join(entry["delta"] for entry in lines)
    models = sorted({{entry["model"] for entry in lines}})
    return text, len(raw_chunks), models, raw

async def cancel_stream_early(ctx, llm, request):
    stream_tag = await llm.invoke("cordis.llm@1.0", "stream_complete", [request])
    stream = ctx.import_resource(stream_tag, "cordis.byte-stream@1.0", wit)
    bad_size_code = None
    try:
        await stream.invoke("cordis.byte-stream@1.0", "read", [0])
    except CordisError as err:
        bad_size_code = err.code
    if bad_size_code != 2:
        raise RuntimeError(f"expected code 2 for read(0), got {{bad_size_code}}")
    first_chunk = await stream.invoke("cordis.byte-stream@1.0", "read", [12])
    if not isinstance(first_chunk, (bytes, bytearray)) or len(first_chunk) == 0:
        raise RuntimeError(f"expected first chunk before cancel, got {{first_chunk!r}}")
    stream.close()
    closed_call_code = None
    try:
        await stream.invoke("cordis.byte-stream@1.0", "read", [12])
    except CordisError as err:
        closed_call_code = err.code
    if closed_call_code != 4:
        raise RuntimeError(f"expected code 4 after close, got {{closed_call_code}}")
    del stream
    del stream_tag
    return len(first_chunk), bad_size_code, closed_call_code

async def execute(ctx):
    llm = await ctx.get("cordis.llm@1.0", wit)
    manage = await ctx.get("cordis.manage@2.0", wit)
    try:
        base_req = {{
            "model": "cordis-witness-model",
            "messages": [
                {{"role": "system", "content": "be deterministic"}},
                {{"role": "user", "content": "alpha beta gamma delta epsilon"}},
            ],
            "max_tokens": None,
        }}
        sync_full = await llm.invoke("cordis.llm@1.0", "complete", [base_req])
        stream_full, full_chunks, full_models, _ = await read_all_stream(ctx, llm, base_req, max_bytes=16)

        capped_req = {{
            "model": "",
            "messages": [{{"role": "user", "content": "one two three four five six"}}],
            "max_tokens": 24,
        }}
        sync_capped = await llm.invoke("cordis.llm@1.0", "complete", [capped_req])
        stream_capped, capped_chunks, capped_models, _ = await read_all_stream(ctx, llm, capped_req, max_bytes=12)

        first_chunk_len, bad_size_code, closed_call_code = await cancel_stream_early(ctx, llm, base_req)
        gc.collect()
        await asyncio.sleep(0.05)

        after_cancel_sync = await llm.invoke("cordis.llm@1.0", "complete", [base_req])
        after_cancel_stream, after_cancel_chunks, _, _ = await read_all_stream(ctx, llm, base_req, max_bytes=20)

        payload = {{
            "sync_full": sync_full,
            "stream_full": stream_full,
            "full_chunks": full_chunks,
            "full_models": full_models,
            "sync_capped": sync_capped,
            "stream_capped": stream_capped,
            "capped_chunks": capped_chunks,
            "capped_models": capped_models,
            "early_cancel_first_chunk_len": first_chunk_len,
            "bad_size_code": bad_size_code,
            "closed_call_code": closed_call_code,
            "after_cancel_sync": after_cancel_sync,
            "after_cancel_stream": after_cancel_stream,
            "after_cancel_chunks": after_cancel_chunks,
            "early_cancel_ok": (
                after_cancel_sync == sync_full
                and after_cancel_stream == sync_full["content"]
            ),
        }}
        tmp = REPORT.with_suffix(".tmp")
        tmp.write_text(json.dumps(payload, ensure_ascii=False), encoding="utf-8")
        tmp.replace(REPORT)
        await manage.invoke("cordis.manage@2.0", "shutdown", [])
    finally:
        llm.close()
        manage.close()

async def apply(ctx, config):
    await ctx.task(lambda: execute(ctx), "llm-consumer-driver")

run(
    "llm-consumer",
    [
        Component(
            name="llm-consumer",
            inject={{"cordis.llm@1.0": True, "cordis.manage@2.0": True}},
            apply=apply,
        )
    ],
    version="0.1.0",
)
"#,
        sdk = serde_json::to_string(&sdk_dir.to_string_lossy().into_owned()).unwrap(),
        report = serde_json::to_string(&report_path.to_string_lossy().into_owned()).unwrap(),
    );
    fs::write(consumer_dir.join("main.py"), script).unwrap();

    let cordis_toml = format!(
        "format_version = 2\n\
         requires_core = \">=0.1.10,<0.2.0\"\n\n\
         [runtime]\n\
         plugin_dir = \".cordis/plugins\"\n\
         source_dirs = [\"plugins\"]\n\
         invoke_timeout_ms = 20000\n\
         checkpoint_ms = 0\n\n\
         [instance.llm]\n\
         plugin = {llm}\n\
         component = \"llm-mock\"\n\n\
         [instance.consumer]\n\
         plugin = \"llm-consumer\"\n\
         component = \"llm-consumer\"\n\
         grants = {{ \"cordis.manage@2\" = [\"shutdown\"] }}\n",
        llm = serde_json::to_string(&llm_lib).unwrap(),
    );
    fs::write(work.join("cordis.toml"), cordis_toml).unwrap();

    let core_bin = bins.join(exe_name("cordis"));
    let stdout_log = fs::File::create(work.join("core.stdout.log")).unwrap();
    let stderr_log = fs::File::create(work.join("core.stderr.log")).unwrap();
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

    let deadline = Instant::now() + Duration::from_secs(30);
    while !report_path.is_file() {
        if let Some(status) = running.0.as_mut().unwrap().try_wait().unwrap() {
            panic!(
                "cordis 在报告生成前退出：{status}\nstderr:\n{}",
                fs::read_to_string(work.join("core.stderr.log")).unwrap_or_default()
            );
        }
        assert!(
            Instant::now() < deadline,
            "等待 LLM 消费报告超时\nstderr:\n{}",
            fs::read_to_string(work.join("core.stderr.log")).unwrap_or_default()
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    running.finish(&work);

    let report: Value = serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    let sync_content = report["sync_full"]["content"].as_str().unwrap();
    let stream_content = report["stream_full"].as_str().unwrap();
    let chunks = report["full_chunks"].as_u64().unwrap();

    assert_eq!(report["sync_full"]["model"], "cordis-witness-model");
    assert_eq!(report["sync_full"]["finish_reason"], "stop");
    assert_eq!(sync_content, "[cordis-llm] alpha beta gamma delta epsilon");
    assert_eq!(
        stream_content.as_bytes(),
        sync_content.as_bytes(),
        "流式拼接内容必须与同步补全逐字节一致：{report}"
    );
    assert_eq!(report["full_models"], json!(["cordis-witness-model"]));
    assert!(chunks > 1, "应产生多块流式拉取，实际 chunks={chunks}");

    // max_tokens 截断一致性验证
    let capped_sync = report["sync_capped"]["content"].as_str().unwrap();
    let capped_stream = report["stream_capped"].as_str().unwrap();
    assert_eq!(report["sync_capped"]["model"], "cordis-echo-1");
    assert_eq!(capped_sync.chars().count(), 24);
    assert_eq!(
        capped_stream.as_bytes(),
        capped_sync.as_bytes(),
        "带 max_tokens 的流式输出必须与同步输出逐字节一致：{report}"
    );
    assert_eq!(report["capped_models"], json!(["cordis-echo-1"]));

    // 负向控制 + 提前取消释放验证
    assert_eq!(report["bad_size_code"], 2);
    assert_eq!(report["closed_call_code"], 4);
    assert!(report["early_cancel_first_chunk_len"].as_u64().unwrap() > 0);
    assert_eq!(report["early_cancel_ok"], true, "{report}");
    assert_eq!(report["after_cancel_sync"]["content"], sync_content);
    assert_eq!(report["after_cancel_stream"], sync_content);

    let witness = json!({
        "witness": "llm_streaming",
        "sync_content": sync_content,
        "stream_content": stream_content,
        "chunks": chunks,
        "early_cancel_ok": true,
    });
    println!("CORDIS_WITNESS\t{witness}");
    case.success();
}
