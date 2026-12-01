//! 端到端验证 `cordis.jobs@1.0`：
//! 经真实 `cordis` + `cordis-host` + `cordis-jobs` cdylib 与两个独立 Python UP/1 调用方，
//! 验证 submit/status/cancel/list、失败诊断、调用方强隔离以及停机状态导出后的重启恢复。

use cordis_testkit::cleanup::TestGuard;
use cordis_testkit::e2e::{Core, build, exe_name, lib_name, python_executable, until, wait_active};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

fn build_artifacts(root: &Path, guard: &TestGuard) -> PathBuf {
    build(
        root,
        guard,
        "jobs-e2e-bins",
        &["cordis-jobs"],
        &[&lib_name("cordis_jobs")],
    )
}

fn write_jobs_caller_plugin(dir: &Path, python_exe: &str, sdk_dir: &Path, work: &Path) {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("cordis-plugin.toml"),
        format!(
            "name = \"jobs-caller\"\nversion = \"0.1.0\"\nsocket = \"process\"\nprotocol = 1\ncommand = [{}, \"-u\", \"main.py\"]\n",
            serde_json::to_string(python_exe).unwrap()
        ),
    )
    .unwrap();
    let script = format!(
        r#"import asyncio, json, pathlib, sys
sys.path.insert(0, {sdk})
from cordis_sdk import Component, CordisError, run
import cordis_sdk.wit as wit

WORK = pathlib.Path({work})

async def command_loop(ctx, label):
    cmd_dir = WORK / "cmd" / label
    res_dir = WORK / "res" / label
    cmd_dir.mkdir(parents=True, exist_ok=True)
    res_dir.mkdir(parents=True, exist_ok=True)
    jobs = await ctx.get("cordis.jobs@1.0", wit)
    try:
        while True:
            files = sorted(p for p in cmd_dir.iterdir() if p.suffix == ".json")
            for path in files:
                out_path = res_dir / path.name
                if out_path.exists():
                    continue
                req = json.loads(path.read_text(encoding="utf-8"))
                try:
                    val = await jobs.invoke("cordis.jobs@1.0", req["method"], req.get("args", []))
                    reply = {{"ok": True, "value": val}}
                except CordisError as err:
                    reply = {{"ok": False, "code": err.code, "message": err.message}}
                except Exception as exc:
                    reply = {{"ok": False, "code": -1, "message": repr(exc)}}
                tmp = out_path.with_suffix(".tmp")
                tmp.write_text(json.dumps(reply, ensure_ascii=False), encoding="utf-8")
                tmp.replace(out_path)
            await asyncio.sleep(0.01)
    finally:
        jobs.close()

async def apply(ctx, config):
    label = str((config or {{}}).get("label", "caller"))
    await ctx.task(lambda: command_loop(ctx, label), f"jobs-caller-{{label}}")

run(
    "jobs-caller",
    [Component(name="caller", inject={{"cordis.jobs@1.0": True}}, apply=apply)],
    version="0.1.0",
)
"#,
        sdk = serde_json::to_string(&sdk_dir.to_string_lossy().into_owned()).unwrap(),
        work = serde_json::to_string(&work.to_string_lossy().into_owned()).unwrap(),
    );
    fs::write(dir.join("main.py"), script).unwrap();
}

fn rpc(work: &Path, instance: &str, seq: u64, method: &str, args: Value) -> Value {
    let cmd_dir = work.join("cmd").join(instance);
    let res_dir = work.join("res").join(instance);
    fs::create_dir_all(&cmd_dir).unwrap();
    fs::create_dir_all(&res_dir).unwrap();
    let file_name = format!("{seq:04}.json");
    let cmd_path = cmd_dir.join(&file_name);
    let tmp_path = cmd_dir.join(format!("{seq:04}.tmp"));
    fs::write(
        &tmp_path,
        serde_json::to_vec(&json!({ "method": method, "args": args })).unwrap(),
    )
    .unwrap();
    fs::rename(&tmp_path, &cmd_path).unwrap();
    let res_path = res_dir.join(&file_name);
    until(
        &format!("等待 {instance}.{method} (#{seq}) 响应"),
        Duration::from_secs(20),
        || {
            fs::read(&res_path)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        },
    )
}

#[test]
fn jobs_submit_status_cancel_list_isolate_callers_and_survive_restart() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let case = TestGuard::for_package(Path::new(env!("CARGO_MANIFEST_DIR")), "jobs-e2e");
    let work = case.directory("jobs-e2e");
    fs::create_dir_all(work.join("plugins")).unwrap();

    let bins = build_artifacts(&root, &case);
    let python_exe = python_executable();
    let sdk_dir = root.join("sdks/python").canonicalize().unwrap();

    let jobs_lib = lib_name("cordis_jobs");
    fs::copy(bins.join(&jobs_lib), work.join("plugins").join(&jobs_lib)).unwrap();
    write_jobs_caller_plugin(
        &work.join("plugins/jobs-caller"),
        &python_exe,
        &sdk_dir,
        &work,
    );

    // poll_interval_ms = 1500：前三个作业连续出队执行完毕后，工作协程立即进入 1500ms 休眠窗口，
    // 从而在无竞态条件下提交并取消 queued 作业，随后再用 sentinel 作业证明工作循环确实再次唤醒。
    let cordis_toml = format!(
        "format_version = 2\n\
         requires_core = \">=0.1.10,<0.2.0\"\n\n\
         [runtime]\n\
         plugin_dir = \".cordis/plugins\"\n\
         source_dirs = [\"plugins\"]\n\
         state_dir = \"state\"\n\
         checkpoint_ms = 0\n\
         invoke_timeout_ms = 30000\n\n\
         [instance.jobs]\n\
         plugin = {jobs}\n\
         component = \"jobs\"\n\
         config = {{ poll_interval_ms = 1500 }}\n\n\
         [instance.caller-a]\n\
         plugin = \"jobs-caller\"\n\
         component = \"caller\"\n\
         config = {{ label = \"caller-a\" }}\n\n\
         [instance.caller-b]\n\
         plugin = \"jobs-caller\"\n\
         component = \"caller\"\n\
         config = {{ label = \"caller-b\" }}\n",
        jobs = serde_json::to_string(&jobs_lib).unwrap(),
    );
    fs::write(work.join("cordis.toml"), cordis_toml).unwrap();

    let core_bin = bins.join(exe_name("cordis"));
    let mut seq_a = 1u64;
    let mut seq_b = 1u64;
    let mut next_a = || {
        let id = seq_a;
        seq_a += 1;
        id
    };
    let mut next_b = || {
        let id = seq_b;
        seq_b += 1;
        id
    };

    // === 第一阶段：启动核心并验证 submit / status / failed / cancel / isolation ===
    let mut running = Core::spawn(&core_bin, &work, "core-run1");
    wait_active(&work, "jobs");
    wait_active(&work, "caller-a");
    wait_active(&work, "caller-b");

    // 1. caller-a 连续提交三个作业：word-count、未知 kind、非法 payload JSON
    let wc_resp = rpc(
        &work,
        "caller-a",
        next_a(),
        "submit",
        json!([{
            "kind": "word-count",
            "payload_json": "{\"text\":\"rust cordis jobs queue\"}",
            "max_retries": 0
        }]),
    );
    assert_eq!(wc_resp["ok"], true, "提交 word-count 失败：{wc_resp}");
    let wc_id = wc_resp["value"].as_str().unwrap().to_owned();

    let bad_kind_resp = rpc(
        &work,
        "caller-a",
        next_a(),
        "submit",
        json!([{
            "kind": "unknown-kind",
            "payload_json": "{}",
            "max_retries": 0
        }]),
    );
    assert_eq!(
        bad_kind_resp["ok"], true,
        "提交未知 kind 失败：{bad_kind_resp}"
    );
    let bad_kind_id = bad_kind_resp["value"].as_str().unwrap().to_owned();

    let bad_payload_resp = rpc(
        &work,
        "caller-a",
        next_a(),
        "submit",
        json!([{
            "kind": "word-count",
            "payload_json": "{not-valid-json",
            "max_retries": 0
        }]),
    );
    assert_eq!(
        bad_payload_resp["ok"], true,
        "提交非法 payload 失败：{bad_payload_resp}"
    );
    let bad_payload_id = bad_payload_resp["value"].as_str().unwrap().to_owned();

    // 2. 等待最后一个作业到达 failed 终态（此时队列已排空，工作协程刚进入 1500ms 休眠窗口）
    let bad_payload_info = until(
        "等待非法 payload 作业到达 failed",
        Duration::from_secs(15),
        || {
            let reply = rpc(
                &work,
                "caller-a",
                next_a(),
                "status",
                json!([bad_payload_id]),
            );
            assert_eq!(reply["ok"], true, "查询 status 失败：{reply}");
            let info = reply["value"].clone();
            (info["state"] == "failed").then_some(info)
        },
    );

    // 3. 立即提交可取消作业并调用 cancel(id)
    let cancel_submit = rpc(
        &work,
        "caller-a",
        next_a(),
        "submit",
        json!([{
            "kind": "echo",
            "payload_json": "{\"tag\":\"to-cancel\"}",
            "max_retries": 0
        }]),
    );
    assert_eq!(
        cancel_submit["ok"], true,
        "提交待取消作业失败：{cancel_submit}"
    );
    let cancel_id = cancel_submit["value"].as_str().unwrap().to_owned();

    let cancel_reply = rpc(&work, "caller-a", next_a(), "cancel", json!([cancel_id]));
    assert_eq!(cancel_reply["ok"], true, "调用 cancel 失败：{cancel_reply}");
    assert_eq!(
        cancel_reply["value"], true,
        "queued 作业取消应返回 true：{cancel_reply}"
    );

    // 校验 word-count 终态与准确计数
    let wc_info = rpc(&work, "caller-a", next_a(), "status", json!([wc_id]));
    assert_eq!(wc_info["ok"], true);
    assert_eq!(wc_info["value"]["state"], "succeeded", "{wc_info}");
    assert!(wc_info["value"]["error"].is_null(), "{wc_info}");
    let wc_result: Value =
        serde_json::from_str(wc_info["value"]["result_json"].as_str().unwrap()).unwrap();
    assert_eq!(wc_result["words"], 4, "词数结果不匹配：{wc_result}");
    assert_eq!(wc_result["chars"], 22, "字符数结果不匹配：{wc_result}");

    // 校验未知 kind 与非法 payload 终态
    let bad_kind_info = rpc(&work, "caller-a", next_a(), "status", json!([bad_kind_id]));
    assert_eq!(bad_kind_info["ok"], true);
    assert_eq!(bad_kind_info["value"]["state"], "failed", "{bad_kind_info}");
    assert!(
        bad_kind_info["value"]["result_json"].is_null(),
        "{bad_kind_info}"
    );
    assert!(
        bad_kind_info["value"]["error"]
            .as_str()
            .is_some_and(|msg| !msg.is_empty() && msg.contains("unknown-kind")),
        "未知 kind 缺少诊断信息：{bad_kind_info}"
    );
    assert!(
        bad_payload_info["result_json"].is_null(),
        "{bad_payload_info}"
    );
    assert!(
        bad_payload_info["error"]
            .as_str()
            .is_some_and(|msg| !msg.is_empty()),
        "非法 payload 缺少诊断信息：{bad_payload_info}"
    );

    // 提交 sentinel 作业并等其完成，证明工作协程重新唤醒并完整轮询了一轮后，已取消作业仍停留在 cancelled
    let sentinel_submit = rpc(
        &work,
        "caller-a",
        next_a(),
        "submit",
        json!([{
            "kind": "echo",
            "payload_json": "{\"sentinel\":true}",
            "max_retries": 0
        }]),
    );
    assert_eq!(sentinel_submit["ok"], true);
    let sentinel_id = sentinel_submit["value"].as_str().unwrap().to_owned();
    until(
        "等待 sentinel 作业完成",
        Duration::from_secs(15),
        || {
            let reply = rpc(&work, "caller-a", next_a(), "status", json!([sentinel_id]));
            assert_eq!(reply["ok"], true);
            (reply["value"]["state"] == "succeeded").then_some(())
        },
    );

    let cancel_status = rpc(&work, "caller-a", next_a(), "status", json!([cancel_id]));
    assert_eq!(cancel_status["ok"], true);
    assert_eq!(
        cancel_status["value"]["state"], "cancelled",
        "已取消作业在工作循环再次唤醒后必须保持 cancelled：{cancel_status}"
    );
    assert!(
        cancel_status["value"]["result_json"].is_null(),
        "{cancel_status}"
    );

    // 取消已完成作业返回 false
    let cancel_done = rpc(&work, "caller-a", next_a(), "cancel", json!([wc_id]));
    assert_eq!(cancel_done["ok"], true);
    assert_eq!(cancel_done["value"], false, "{cancel_done}");

    // 4. list() 与跨调用方强隔离验证
    let list_a = rpc(&work, "caller-a", next_a(), "list", json!([]));
    assert_eq!(list_a["ok"], true);
    let ids_a: Vec<String> = list_a["value"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| {
            assert_eq!(j["caller"], "instance:caller-a", "{j}");
            j["id"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(
        ids_a.len(),
        5,
        "caller-a 应看到全部 5 个自有作业：{ids_a:?}"
    );
    for expected in [
        &wc_id,
        &bad_kind_id,
        &bad_payload_id,
        &cancel_id,
        &sentinel_id,
    ] {
        assert!(ids_a.contains(expected), "缺少作业 {expected}");
    }

    let list_b = rpc(&work, "caller-b", next_b(), "list", json!([]));
    assert_eq!(list_b["ok"], true);
    assert_eq!(
        list_b["value"],
        json!([]),
        "caller-b 不得看到 caller-a 的作业：{list_b}"
    );

    let status_b_on_a = rpc(&work, "caller-b", next_b(), "status", json!([wc_id]));
    assert_eq!(status_b_on_a["ok"], true);
    assert!(
        status_b_on_a["value"].is_null(),
        "caller-b 查询 caller-a 作业应返回 None：{status_b_on_a}"
    );

    // cordis-jobs 对越权取消其他调用方作业返回错误码 9（权限拒绝）或 false；此处必须拒绝且不改变原作业状态
    let cancel_b_on_a = rpc(&work, "caller-b", next_b(), "cancel", json!([wc_id]));
    assert!(
        (cancel_b_on_a["ok"] == false && cancel_b_on_a["code"] == 9)
            || (cancel_b_on_a["ok"] == true && cancel_b_on_a["value"] == false),
        "caller-b 尝试取消 caller-a 作业必须被拒绝：{cancel_b_on_a}"
    );
    let cancel_b_unknown = rpc(
        &work,
        "caller-b",
        next_b(),
        "cancel",
        json!(["missing-job"]),
    );
    assert_eq!(cancel_b_unknown["ok"], true);
    assert_eq!(cancel_b_unknown["value"], false);

    // === 第二阶段：优雅停机导出 jobs.state@1 并在同一 state_dir 重启 ===
    running.terminate();
    assert!(
        work.join("state/jobs.state").is_file(),
        "优雅停机后应存在持久化检查点 state/jobs.state"
    );

    let mut running2 = Core::spawn(&core_bin, &work, "core-run2");
    wait_active(&work, "jobs");
    wait_active(&work, "caller-a");
    wait_active(&work, "caller-b");

    let wc_after = rpc(&work, "caller-a", next_a(), "status", json!([wc_id]));
    assert_eq!(wc_after["ok"], true);
    assert_eq!(wc_after["value"]["state"], "succeeded", "{wc_after}");
    let wc_after_result: Value =
        serde_json::from_str(wc_after["value"]["result_json"].as_str().unwrap()).unwrap();
    assert_eq!(wc_after_result["words"], 4);

    let bad_kind_after = rpc(&work, "caller-a", next_a(), "status", json!([bad_kind_id]));
    assert_eq!(bad_kind_after["ok"], true);
    assert_eq!(
        bad_kind_after["value"]["state"], "failed",
        "{bad_kind_after}"
    );
    assert!(bad_kind_after["value"]["result_json"].is_null());
    assert!(
        bad_kind_after["value"]["error"]
            .as_str()
            .is_some_and(|msg| !msg.is_empty())
    );

    let bad_payload_after = rpc(
        &work,
        "caller-a",
        next_a(),
        "status",
        json!([bad_payload_id]),
    );
    assert_eq!(bad_payload_after["ok"], true);
    assert_eq!(
        bad_payload_after["value"]["state"], "failed",
        "{bad_payload_after}"
    );
    assert!(bad_payload_after["value"]["result_json"].is_null());

    let cancel_after = rpc(&work, "caller-a", next_a(), "status", json!([cancel_id]));
    assert_eq!(cancel_after["ok"], true);
    assert_eq!(
        cancel_after["value"]["state"], "cancelled",
        "{cancel_after}"
    );
    assert!(cancel_after["value"]["result_json"].is_null());

    let list_a_after = rpc(&work, "caller-a", next_a(), "list", json!([]));
    assert_eq!(list_a_after["ok"], true);
    assert_eq!(list_a_after["value"].as_array().unwrap().len(), 5);

    let list_b_after = rpc(&work, "caller-b", next_b(), "list", json!([]));
    assert_eq!(list_b_after["ok"], true);
    assert_eq!(list_b_after["value"], json!([]));

    let status_b_after = rpc(&work, "caller-b", next_b(), "status", json!([wc_id]));
    assert_eq!(status_b_after["ok"], true);
    assert!(status_b_after["value"].is_null());

    running2.terminate();
    case.success();
}
