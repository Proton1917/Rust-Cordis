//! 端到端验证 `cordis.secrets@1.0`：
//! 经真实 `cordis` + `cordis-host` + `cordis-secrets` cdylib 与独立 Python UP/1 调用方及管理方，
//! 验证 Unix `0644` 权限拒收、`0600` 授权读取、已授权但缺失键返回 `Ok(None)`、
//! 越权读取返回 `code == 9`、伪造 `cordis.caller` 拦截（`code == 9`），
//! 以及 `cordis.manage@2.0::configure` 撤销授权后立即生效。

use cordis_testkit::cleanup::TestGuard;
use cordis_testkit::e2e::{
    Core, build, exe_name, lib_name, python_executable, send_op, wait_active,
};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
};

fn build_artifacts(root: &Path, guard: &TestGuard) -> PathBuf {
    build(
        root,
        guard,
        "secrets-e2e-bins",
        &["cordis-secrets"],
        &[&lib_name("cordis_secrets")],
    )
}

fn write_driver_plugin(dir: &Path, python_exe: &str, sdk_dir: &Path, work: &Path) {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("cordis-plugin.toml"),
        format!(
            "name = \"secrets-driver\"\nversion = \"0.1.0\"\nsocket = \"process\"\nprotocol = 1\ncommand = [{}, \"-u\", \"main.py\"]\n",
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

async def handle_reader(ctx, req):
    op = req["op"]
    if op == "get":
        secrets = await ctx.get("cordis.secrets@1.0", wit)
        try:
            return await secrets.invoke("cordis.secrets@1.0", "get", [req["key"]])
        finally:
            secrets.close()
    if op == "forge_caller":
        try:
            forged = await ctx.intercept(
                "cordis.secrets@1.0",
                {{"cordis.caller": {{"instance": req["target"]}}}},
            )
        except CordisError as err:
            return {{"derive_rejected": True, "code": err.code, "message": err.message}}
        forged_secrets = await forged.get("cordis.secrets@1.0", wit)
        try:
            value = await forged_secrets.invoke("cordis.secrets@1.0", "get", [req["key"]])
            return {{"derive_rejected": False, "value": value}}
        except CordisError as err:
            return {{"derive_rejected": False, "code": err.code, "message": err.message}}
        finally:
            forged_secrets.close()
    raise RuntimeError(f"unknown reader op: {{op}}")

async def handle_admin(ctx, req):
    op = req["op"]
    manage = await ctx.get("cordis.manage@2.0", wit)
    try:
        if op == "configure":
            ticket = await manage.invoke(
                "cordis.manage@2.0",
                "configure",
                [req["instance"], req["config"]],
            )
            ticket_id = ticket["id"]
            while True:
                outcome = await manage.invoke("cordis.manage@2.0", "result", [ticket_id])
                if outcome is not None and outcome.get("state") != "pending":
                    return outcome
                await asyncio.sleep(0.02)
        if op == "shutdown":
            return await manage.invoke("cordis.manage@2.0", "shutdown", [])
    finally:
        manage.close()
    raise RuntimeError(f"unknown admin op: {{op}}")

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

async def apply_reader(ctx, config):
    label = str((config or {{}}).get("label", "reader"))
    await ctx.task(lambda: command_loop(ctx, label, handle_reader), f"secrets-reader-{{label}}")

async def apply_admin(ctx, config):
    label = str((config or {{}}).get("label", "admin"))
    await ctx.task(lambda: command_loop(ctx, label, handle_admin), f"secrets-admin-{{label}}")

run(
    "secrets-driver",
    [
        Component(name="reader", inject={{"cordis.secrets@1.0": True}}, apply=apply_reader),
        Component(name="admin", inject={{"cordis.manage@2.0": True}}, apply=apply_admin),
    ],
    version="0.1.0",
)
"#,
        sdk = serde_json::to_string(&sdk_dir.to_string_lossy().into_owned()).unwrap(),
        work = serde_json::to_string(&work.to_string_lossy().into_owned()).unwrap(),
    );
    fs::write(dir.join("main.py"), script).unwrap();
}

#[test]
fn secrets_grants_absent_key_forged_caller_permissions_and_reload() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let case = TestGuard::for_package(Path::new(env!("CARGO_MANIFEST_DIR")), "secrets-e2e");
    let bins = build_artifacts(&root, &case);
    let python_exe = python_executable();
    let sdk_dir = root.join("sdks/python").canonicalize().unwrap();
    let core_bin = bins.join(exe_name("cordis"));
    let secrets_lib = lib_name("cordis_secrets");

    // === 第一阶段（Unix）：0644 过宽权限密钥文件必须被 cordis-secrets 拒绝 ===
    #[cfg(unix)]
    {
        use cordis_testkit::e2e::{read_status, until};
        use std::{os::unix::fs::PermissionsExt, time::Duration};

        let bad_work = case.directory("secrets-perm-0644");
        fs::create_dir_all(bad_work.join("plugins")).unwrap();
        fs::copy(
            bins.join(&secrets_lib),
            bad_work.join("plugins").join(&secrets_lib),
        )
        .unwrap();
        let bad_secret = bad_work.join("too-open.env");
        fs::write(&bad_secret, "SECRET_A=secret-a\n").unwrap();
        fs::set_permissions(&bad_secret, fs::Permissions::from_mode(0o644)).unwrap();

        let bad_toml = format!(
            "format_version = 2\n\
             requires_core = \">=0.1.10,<0.2.0\"\n\n\
             [runtime]\n\
             plugin_dir = \".cordis/plugins\"\n\
             source_dirs = [\"plugins\"]\n\
             state_dir = \"state\"\n\
             checkpoint_ms = 0\n\
             invoke_timeout_ms = 30000\n\n\
             [instance.secrets]\n\
             plugin = {secrets}\n\
             component = \"secrets\"\n\
             config = {{ file = \"too-open.env\", grants = {{ reader-a = [\"SECRET_A\"] }} }}\n",
            secrets = serde_json::to_string(&secrets_lib).unwrap(),
        );
        fs::write(bad_work.join("cordis.toml"), bad_toml).unwrap();

        let mut bad_run = Core::spawn(&core_bin, &bad_work, "core-perm-0644");
        let failed_snap = until(
            "等待 0644 权限密钥文件导致 secrets 实例失败",
            Duration::from_secs(30),
            || {
                let snap = read_status(&bad_work)?;
                let inst = snap["instances"]
                    .as_array()?
                    .iter()
                    .find(|item| item["name"] == "secrets")?;
                (inst["state"] == "failed").then_some(snap)
            },
        );
        let serialized = serde_json::to_string(&failed_snap).unwrap();
        assert!(
            serialized.contains("0644"),
            "0644 权限拒收诊断应包含实际权限 0644：{failed_snap}"
        );
        bad_run.terminate();
    }

    // === 第二阶段：0600 密钥文件 + 双调用方授权隔离 + 缺失键区分 + 伪造拦截 + 动态撤销 ===
    let work = case.directory("secrets-grants");
    fs::create_dir_all(work.join("plugins")).unwrap();
    fs::copy(
        bins.join(&secrets_lib),
        work.join("plugins").join(&secrets_lib),
    )
    .unwrap();
    write_driver_plugin(
        &work.join("plugins/secrets-driver"),
        &python_exe,
        &sdk_dir,
        &work,
    );

    let secret_file = work.join("secrets.env");
    fs::write(
        &secret_file,
        "# e2e secrets\nSECRET_A=secret-a\nSECRET_B=secret-b\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&secret_file, fs::Permissions::from_mode(0o600)).unwrap();
    }

    let cordis_toml = format!(
        "format_version = 2\n\
         requires_core = \">=0.1.10,<0.2.0\"\n\n\
         [runtime]\n\
         plugin_dir = \".cordis/plugins\"\n\
         source_dirs = [\"plugins\"]\n\
         state_dir = \"state\"\n\
         checkpoint_ms = 0\n\
         confirm_ms = 0\n\
         invoke_timeout_ms = 30000\n\
         lifecycle_timeout_ms = 15000\n\n\
         [instance.secrets]\n\
         plugin = {secrets}\n\
         component = \"secrets\"\n\
         config = {{ file = \"secrets.env\", grants = {{ reader-a = [\"SECRET_A\", \"GRANTED_ABSENT\"], reader-b = [\"SECRET_B\"] }} }}\n\n\
         [instance.reader-a]\n\
         plugin = \"secrets-driver\"\n\
         component = \"reader\"\n\
         config = {{ label = \"reader-a\" }}\n\n\
         [instance.reader-b]\n\
         plugin = \"secrets-driver\"\n\
         component = \"reader\"\n\
         config = {{ label = \"reader-b\" }}\n\n\
         [instance.admin]\n\
         plugin = \"secrets-driver\"\n\
         component = \"admin\"\n\
         config = {{ label = \"admin\" }}\n\
         grants = {{ \"cordis.manage@2\" = [\"configure\", \"shutdown\"] }}\n",
        secrets = serde_json::to_string(&secrets_lib).unwrap(),
    );
    fs::write(work.join("cordis.toml"), cordis_toml).unwrap();

    let mut running = Core::spawn(&core_bin, &work, "core-grants");
    wait_active(&work, "secrets");
    wait_active(&work, "reader-a");
    wait_active(&work, "reader-b");
    wait_active(&work, "admin");

    let mut seq_a = 1u64;
    let mut seq_b = 1u64;
    let mut seq_admin = 1u64;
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
    let mut next_admin = || {
        let id = seq_admin;
        seq_admin += 1;
        id
    };

    // 1. reader-a 读取已授权存在的键 -> Some("secret-a")
    let a_ok = send_op(
        &work,
        "reader-a",
        next_a(),
        json!({ "op": "get", "key": "SECRET_A" }),
    );
    assert_eq!(a_ok["ok"], true, "reader-a 读取 SECRET_A 失败：{a_ok}");
    assert_eq!(a_ok["value"], "secret-a", "{a_ok}");

    // 2. reader-a 读取已授权但密钥文件中不存在的键 -> Ok(None)（区分缺席与未授权）
    let a_absent = send_op(
        &work,
        "reader-a",
        next_a(),
        json!({ "op": "get", "key": "GRANTED_ABSENT" }),
    );
    assert_eq!(
        a_absent["ok"], true,
        "已授权但缺失的键应返回 Ok(None) 而非报错：{a_absent}"
    );
    assert!(
        a_absent["value"].is_null(),
        "已授权但缺失的键应返回 null：{a_absent}"
    );

    // 3. reader-a 读取 reader-b 的键 -> 拒绝且错误码为 9
    let a_denied = send_op(
        &work,
        "reader-a",
        next_a(),
        json!({ "op": "get", "key": "SECRET_B" }),
    );
    assert_eq!(a_denied["ok"], false, "未授权读取必须被拒绝：{a_denied}");
    assert_eq!(
        a_denied["code"], 9,
        "未授权读取应返回权限错误码 9：{a_denied}"
    );

    // 4. reader-b 读取自己的键 -> Some("secret-b")，尝试伪造 cordis.caller -> code == 9
    let b_ok = send_op(
        &work,
        "reader-b",
        next_b(),
        json!({ "op": "get", "key": "SECRET_B" }),
    );
    assert_eq!(b_ok["ok"], true, "{b_ok}");
    assert_eq!(b_ok["value"], "secret-b", "{b_ok}");

    let b_forge = send_op(
        &work,
        "reader-b",
        next_b(),
        json!({ "op": "forge_caller", "target": "reader-a", "key": "SECRET_A" }),
    );
    assert_eq!(b_forge["ok"], true, "伪造检查执行异常：{b_forge}");
    assert_eq!(
        b_forge["value"]["derive_rejected"], true,
        "核心应拒绝插件设置受信键 cordis.caller：{b_forge}"
    );
    assert_eq!(
        b_forge["value"]["code"], 9,
        "伪造 cordis.caller 应返回权限错误码 9：{b_forge}"
    );

    // 5. admin 通过 cordis.manage@2.0::configure 撤销 reader-a 的全部密钥授权
    let revoke = send_op(
        &work,
        "admin",
        next_admin(),
        json!({
            "op": "configure",
            "instance": "secrets",
            "config": {
                "file": "secrets.env",
                "grants": {
                    "reader-b": ["SECRET_B"]
                }
            }
        }),
    );
    assert_eq!(revoke["ok"], true, "configure 撤销授权调用失败：{revoke}");
    assert!(
        matches!(
            revoke["value"]["state"].as_str(),
            Some("succeeded" | "committed_with_cleanup")
        ),
        "configure 撤销授权批次应提交成功：{revoke}"
    );

    wait_active(&work, "secrets");
    wait_active(&work, "reader-a");
    wait_active(&work, "reader-b");

    // 撤销后 reader-a 读取原已授权键 SECRET_A 必须返回 code == 9
    let a_revoked = send_op(
        &work,
        "reader-a",
        next_a(),
        json!({ "op": "get", "key": "SECRET_A" }),
    );
    assert_eq!(
        a_revoked["ok"], false,
        "撤销授权后 reader-a 必须无法再读取 SECRET_A：{a_revoked}"
    );
    assert_eq!(
        a_revoked["code"], 9,
        "撤销授权后应返回权限错误码 9：{a_revoked}"
    );

    // reader-b 的授权不受影响
    let b_still_ok = send_op(
        &work,
        "reader-b",
        next_b(),
        json!({ "op": "get", "key": "SECRET_B" }),
    );
    assert_eq!(b_still_ok["ok"], true, "{b_still_ok}");
    assert_eq!(b_still_ok["value"], "secret-b", "{b_still_ok}");

    // 优雅关闭核心
    let shutdown = send_op(&work, "admin", next_admin(), json!({ "op": "shutdown" }));
    assert_eq!(shutdown["ok"], true, "shutdown 调用失败：{shutdown}");
    running.wait_exit();

    // 确认密钥明文未泄漏到核心状态快照或日志
    for path in [
        work.join("state/status.json"),
        work.join("core-grants.stdout.log"),
        work.join("core-grants.stderr.log"),
    ] {
        if path.is_file() {
            let content = fs::read(&path).unwrap();
            for secret in [b"secret-a".as_slice(), b"secret-b".as_slice()] {
                assert!(
                    !content.windows(secret.len()).any(|window| window == secret),
                    "密钥明文不得出现在 {}",
                    path.display()
                );
            }
        }
    }

    case.success();
}
