/**
 * E3 C1 + C2 Real End-to-End Verification against live `cordis` core + `cordis-host`:
 *
 * 1. C1: Loads 3 authentic `import { Context, Service } from 'cordis'` JS plugins in `cordis.toml`:
 *    - `js-base` (provides `compat.base@1.0`)
 *    - `js-mid` (injects `compat.base@1.0`, provides `compat.mid@1.0`, registers LIFO effects)
 *    - `js-leaf` (injects `compat.mid@1.0`, registers LIFO effects)
 *    Verifies `cordis status` reports all 3 `active`, then removes `js-base` via `cordis.manage@2`
 *    and verifies `js-mid` & `js-leaf` unwind their JS effects in strict LIFO order and enter `pending`!
 *
 * 2. C2: Single `cordis.toml` simultaneously loading:
 *    - Rust native `kv-mem` (`kv@1.0`)
 *    - Python UP/1 plugin (provides `py.echo@1.0`, calls JS `compat.greeter@1.0`, drives verification)
 *    - Original JS `import { Context, Service } from 'cordis'` plugin (consumes Rust `ctx.kv` and
 *      Python `ctx.pyEcho`, provides `compat.greeter@1.0`)
 *    Verifies 3-way cross-language calls AND hot-replaces Rust `kv-mem` via `cordis.manage@2`,
 *    confirming the JS plugin tears down its old epoch (LIFO cleanup), automatically rebinds to
 *    the new Rust `kv-mem` provider, and reads back the inherited KV value!
 */

import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "../..");
const HOST_SCRIPT = path.resolve(ROOT, "hosts/cordis-compat-node/src/host.mjs");
const PYTHON_SDK = path.resolve(ROOT, "sdks/python");

const IS_WIN = process.platform === "win32";
const EXE_SUFFIX = IS_WIN ? ".exe" : "";
const LIB_PREFIX = IS_WIN ? "" : "lib";
const LIB_SUFFIX = IS_WIN ? ".dll" : process.platform === "darwin" ? ".dylib" : ".so";

function resolvePython() {
    if (process.env.CORDIS_PYTHON) return process.env.CORDIS_PYTHON;
    const condaCheck = spawnSync("conda", ["run", "--no-capture-output", "-n", "base", "python", "-c", "import sys; print(sys.executable)"], {
        encoding: "utf8",
    });
    if (condaCheck.status === 0 && condaCheck.stdout.trim()) {
        return condaCheck.stdout.trim();
    }
    const candidate = IS_WIN ? "python" : "python3";
    const res = spawnSync(candidate, ["-c", "import sys; print(sys.executable)"], { encoding: "utf8" });
    if (res.status !== 0) throw new Error(`Failed to locate python: ${res.stderr}`);
    return res.stdout.trim();
}

function buildBinaries() {
    const targetDir = path.join(ROOT, "target/shared");
    const res = spawnSync(
        "cargo",
        ["build", "-p", "cordis-runtime", "-p", "cordis-host", "-p", "kv-mem", "--target-dir", targetDir],
        { cwd: ROOT, stdio: "inherit" },
    );
    if (res.status !== 0) {
        throw new Error("cargo build failed for E3 E2E binaries");
    }
    const debugDir = path.join(targetDir, "debug");
    return {
        cordis: path.join(debugDir, `cordis${EXE_SUFFIX}`),
        host: path.join(debugDir, `cordis-host${EXE_SUFFIX}`),
        kvLib: path.join(debugDir, `${LIB_PREFIX}kv_mem${LIB_SUFFIX}`),
    };
}

async function waitForFile(filePath, child, stderrPath, timeoutMs = 45000) {
    const deadline = Date.now() + timeoutMs;
    while (!fs.existsSync(filePath)) {
        if (child.exitCode !== null) {
            const err = fs.existsSync(stderrPath) ? fs.readFileSync(stderrPath, "utf8") : "";
            throw new Error(`cordis exited early (${child.exitCode}):\n${err}`);
        }
        if (Date.now() > deadline) {
            const err = fs.existsSync(stderrPath) ? fs.readFileSync(stderrPath, "utf8") : "";
            throw new Error(`Timed out waiting for ${filePath}:\n${err}`);
        }
        await new Promise((r) => setTimeout(r, 60));
    }
}

async function runE3Verification() {
    const bins = buildBinaries();
    const pythonExe = resolvePython();
    const work = path.join(ROOT, "target/tmp", `e3-compat-e2e-${process.pid}-${Date.now()}`);
    fs.mkdirSync(path.join(work, "plugins/compat-js"), { recursive: true });
    fs.mkdirSync(path.join(work, "plugins/py-bridge"), { recursive: true });
    fs.mkdirSync(path.join(work, "bin"), { recursive: true });

    // Copy runtime binaries so cordis discovers sibling cordis-host cleanly
    fs.copyFileSync(bins.cordis, path.join(work, "bin", path.basename(bins.cordis)));
    fs.copyFileSync(bins.host, path.join(work, "bin", path.basename(bins.host)));
    const kvLibName = path.basename(bins.kvLib);
    fs.copyFileSync(bins.kvLib, path.join(work, "plugins", kvLibName));
    // Stage Python kv-py (same kv@1.0 contract & kv.snapshot@1 state schema) as replacement provider in C2!
    const kvV2Path = path.join(work, "kv-py-v2");
    fs.cpSync(path.join(ROOT, "plugins/kv-py"), kvV2Path, { recursive: true });
    fs.writeFileSync(
        path.join(kvV2Path, "launch.py"),
        `import sys
sys.path.insert(0, ${JSON.stringify(PYTHON_SDK)})
import runpy
runpy.run_module("kv_py", run_name="__main__")
`,
    );
    fs.writeFileSync(
        path.join(kvV2Path, "cordis-plugin.toml"),
        `name = "kv"
version = "0.1.0"
socket = "process"
protocol = 1
command = [${JSON.stringify(pythonExe)}, "-u", "launch.py"]
`,
    );

    const lifoLogPath = path.join(work, "js-lifo.log");
    const reportPath = path.join(work, "e3-report.json");
    const compatDir = path.join(work, "plugins/compat-js");

    // --- 3 Authentic upstream `import { Context, Service } from 'cordis'` plugins ---

    // Plugin 1 (C1 base): provides `base` service
    fs.writeFileSync(
        path.join(compatDir, "base.mjs"),
        `import { Service } from "cordis";
export default class BaseService extends Service {
    static name = "base";
    constructor(ctx) {
        super(ctx, "base", true);
    }
    async start() {
        if (this.config.fail_start) {
            await new Promise(resolve => setImmediate(resolve));
            throw new Error("base startup rejected");
        }
    }
    token() {
        return "base-ok";
    }
}
`,
    );

    // Plugin 2 (C1 mid): injects `base`, provides `mid`, logs strict LIFO effect disposal
    fs.writeFileSync(
        path.join(compatDir, "mid.mjs"),
        `import fs from "node:fs";
import { Service } from "cordis";
const LOG = ${JSON.stringify(lifoLogPath)};
export default class MidService extends Service {
    static name = "mid";
    static inject = ["base"];
    constructor(ctx) {
        super(ctx, "mid", true);
        ctx.effect(() => {
            fs.appendFileSync(LOG, "mid:init-1\\n");
            return () => fs.appendFileSync(LOG, "mid:dispose-1\\n");
        });
        ctx.effect(() => {
            fs.appendFileSync(LOG, "mid:init-2\\n");
            return () => fs.appendFileSync(LOG, "mid:dispose-2\\n");
        });
    }
    async chain() {
        const b = await this.ctx.base.token();
        return "mid->" + b;
    }
}
`,
    );

    // Plugin 3 (C1 + C2 cross-language): injects Rust `kv`, Python `pyEcho`, and JS `mid`; provides `greeter`
    fs.writeFileSync(
        path.join(compatDir, "greeter.mjs"),
        `import fs from "node:fs";
import { Service } from "cordis";
const LOG = ${JSON.stringify(lifoLogPath)};
let epochCounter = 0;
export default class GreeterService extends Service {
    static name = "greeter";
    static inject = ["kv", "pyEcho", "mid"];
    constructor(ctx) {
        super(ctx, "greeter", true);
        const myEpoch = ++epochCounter;
        this.epoch = myEpoch;
        ctx.effect(() => {
            fs.appendFileSync(LOG, "greeter:init-epoch-" + myEpoch + "\\n");
            return () => fs.appendFileSync(LOG, "greeter:dispose-epoch-" + myEpoch + "\\n");
        });
    }
    async greet(name) {
        const echoed = await this.ctx.pyEcho.echo("hi " + name);
        const midVal = await this.ctx.mid.chain();
        const encoded = new TextEncoder().encode("from-js:" + name);
        await this.ctx.kv.put("js-key", encoded);
        const back = await this.ctx.kv.get("js-key");
        const decoded = back ? new TextDecoder().decode(new Uint8Array(back)) : null;
        return {
            epoch: this.epoch,
            echoed,
            midVal,
            kvRoundtrip: decoded,
        };
    }
    async readKv(key) {
        const back = await this.ctx.kv.get(key);
        return {
            epoch: this.epoch,
            value: back ? new TextDecoder().decode(new Uint8Array(back)) : null,
        };
    }
}
`,
    );

    // Python 消费者观察同步 watcher 引起的服务重绑与最终撤回。
    fs.writeFileSync(
        path.join(compatDir, "parent-child.mjs"),
        `export default function parentPlugin(ctx) {
    const provider = label => ({ ping() { return label; } });
    let scopeB, scopeC, retiredContext;
    let onA = () => {
        scopeB = ctx.plugin(child => child.provide("childSvc", provider("child-B")));
    };
    ctx.inject(["childSvc"], (ready) => {
        if (ready.childSvc.ping() === "child-A") onA();
    });
    const scopeA = ctx.plugin(child => {
        retiredContext = child;
        child.provide("childSvc", provider("child-A"));
    });
    ctx.provide("parentCtrl", {
        status() {
            return "parent-running";
        },
        async replaceChild() {
            onA = () => {
                scopeC = ctx.plugin(child => child.provide("childSvc", provider("child-C")));
            };
            await scopeB.disposeAsync();
            return ctx.childSvc.ping();
        },
        async dropChild() {
            let withdrawn;
            onA = () => { withdrawn = scopeA.disposeAsync(); };
            await scopeC.disposeAsync();
            await withdrawn;
            await Promise.resolve().then(() => retiredContext.provide("childSvc", provider("late")));
            return "child-dropped";
        },
        async rejectedExport() {
            const failure = new Promise(resolve => ctx.once("internal/error", error => resolve(error.message)));
            const attempt = ctx.plugin(child => child.provide("undeclared", provider("rejected")));
            try { return await failure; }
            finally { await attempt.disposeAsync(); }
        },
        async rejectedEffect() {
            const failure = new Promise(resolve => ctx.once("internal/error", error => resolve(error.message)));
            ctx.effect(async () => { throw new Error("child effect rejected"); });
            return await failure;
        },
    });
}
`,
    );

    fs.writeFileSync(
        path.join(compatDir, "compat-plugins.json"),
        "\uFEFF" + JSON.stringify(
            {
                name: "compat-js",
                version: "0.1.0",
                plugins: [
                    { name: "js-unavailable", entry: "./not-installed.mjs" },
                    {
                        name: "js-base",
                        entry: "./base.mjs",
                        provides: ["base"],
                        interfaces: { base: "compat.base@1.0" },
                    },
                    {
                        name: "js-mid",
                        entry: "./mid.mjs",
                        inject: { base: { interface: "compat.base@1.0", required: true } },
                        provides: ["mid"],
                        interfaces: { base: "compat.base@1.0", mid: "compat.mid@1.0" },
                    },
                    {
                        name: "js-greeter",
                        entry: "./greeter.mjs",
                        inject: {
                            kv: { interface: "kv@1.0", required: true },
                            pyEcho: { interface: "py.echo@1.0", required: true },
                            mid: { interface: "compat.mid@1.0", required: true },
                        },
                        provides: ["greeter"],
                        interfaces: {
                            kv: "kv@1.0",
                            pyEcho: "py.echo@1.0",
                            mid: "compat.mid@1.0",
                            greeter: "compat.greeter@1.0",
                        },
                    },
                    {
                        name: "js-parent",
                        entry: "./parent-child.mjs",
                        provides: ["parentCtrl", "childSvc"],
                        interfaces: {
                            parentCtrl: "compat.parent-ctrl@1.0",
                            childSvc: "compat.child-svc@1.0",
                        },
                    },
                ],
            },
            null,
            2,
        ),
    );

    fs.writeFileSync(
        path.join(compatDir, "cordis-plugin.toml"),
        `name = "compat-js"
version = "0.1.0"
socket = "process"
protocol = 1
command = [${JSON.stringify(process.execPath)}, ${JSON.stringify(HOST_SCRIPT)}, "--manifest", "compat-plugins.json"]
`,
    );

    // --- Python UP/1 plugin: provides `py.echo@1.0` AND runs C1 + C2 verification driver ---
    const pyDir = path.join(work, "plugins/py-bridge");
    fs.writeFileSync(
        path.join(pyDir, "cordis-plugin.toml"),
        `name = "py-bridge"
version = "0.1.0"
socket = "process"
command = [${JSON.stringify(pythonExe)}, "-u", "main.py"]
`,
    );

    const probeLogPath = path.join(work, "py-probe.jsonl");
    fs.writeFileSync(
        path.join(pyDir, "main.py"),
        `import asyncio, json, pathlib, sys
sys.path.insert(0, ${JSON.stringify(PYTHON_SDK)})
from cordis_sdk import Component, run
import cordis_sdk.wit as wit

REPORT = pathlib.Path(${JSON.stringify(reportPath)})
PROBE_LOG = pathlib.Path(${JSON.stringify(probeLogPath)})
KV_V2 = ${JSON.stringify(kvV2Path)}

class PyEchoBinding:
    Tagged = wit.Tagged
    SCHEMA = {
        "services": [
            {
                "interface": "py.echo@1.0",
                "class": "PyEcho",
                "methods": [{"name": "echo"}],
            }
        ]
    }
    @staticmethod
    async def dispatch(provider, transport, interface, method, args):
        if method == "echo":
            return f"py-echo:{args[0]}"
        raise RuntimeError(f"unknown method {method}")

async def apply_echo(ctx, config):
    await ctx.provide("py.echo@1.0", object(), PyEchoBinding)

child_consumer_log = pathlib.Path(${JSON.stringify(path.join(work, "py-child-consumer.log"))})
async def apply_child_consumer(ctx, config):
    svc = await ctx.get("compat.child-svc@1.0", wit)
    async def body(scope):
        async def cleanup(_c):
            svc.close()
            with child_consumer_log.open("a", encoding="utf-8") as f:
                f.write("withdrawn\\n")
        await scope.defer(cleanup)
    await ctx.effect(body, "py-child-consumer")
    pong = await svc.invoke("compat.child-svc@1.0", "ping", [])
    with child_consumer_log.open("a", encoding="utf-8") as f:
        f.write(f"active:{pong}\\n")

probe_runs = 0
async def apply_probe(ctx, config):
    global probe_runs
    probe_runs += 1
    run_no = probe_runs
    async def run_once():
        greeter = await ctx.get("compat.greeter@1.0", wit)
        try:
            if run_no == 1:
                data = await greeter.invoke("compat.greeter@1.0", "greet", ["cordis"])
                entry = {"run": run_no, "kind": "greet", "data": data}
            else:
                data = await greeter.invoke("compat.greeter@1.0", "read_kv", ["js-key"])
                entry = {"run": run_no, "kind": "read_kv", "data": data}
            with PROBE_LOG.open("a", encoding="utf-8") as f:
                f.write(json.dumps(entry, ensure_ascii=False) + "\\n")
        finally:
            greeter.close()
    await ctx.task(run_once, f"py-probe-{run_no}")

def read_probe_entries():
    if not PROBE_LOG.exists():
        return []
    return [json.loads(line) for line in PROBE_LOG.read_text(encoding="utf-8").splitlines() if line.strip()]

async def wait_probe_count(expected):
    for _ in range(300):
        entries = read_probe_entries()
        if len(entries) >= expected:
            return entries
        await asyncio.sleep(0.05)
    raise RuntimeError(f"probe entries did not reach {expected}, got {read_probe_entries()}")

async def wait_ticket(manage, ticket_id):
    for _ in range(300):
        outcome = await manage.invoke("cordis.manage@2.0", "result", [ticket_id])
        if outcome and outcome.get("state") != "pending":
            return outcome
        await asyncio.sleep(0.05)
    raise RuntimeError(f"ticket {ticket_id} timed out")

async def wait_instance_state(rt, name, expected_state, old_bindings=None):
    for _ in range(200):
        snap = await rt.invoke("cordis.runtime@1.3", "snapshot", [])
        for item in snap["instances"]:
            if item["name"] == name:
                if item["state"] == expected_state and (old_bindings is None or item.get("bindings") != old_bindings):
                    return snap
        await asyncio.sleep(0.05)
    raise RuntimeError(f"instance {name} did not reach state {expected_state}")

async def run_driver(ctx):
    result = {}
    rt = await ctx.get("cordis.runtime@1.3", wit)
    manage = await ctx.get("cordis.manage@2.0", wit)
    try:
        # Wait until all 3 JS compat instances are active in Rust core and probe #1 finishes
        await wait_instance_state(rt, "js-base", "active")
        await wait_instance_state(rt, "js-mid", "active")
        snap_c1 = await wait_instance_state(rt, "js-greeter", "active")
        unavailable = await wait_instance_state(rt, "js-unavailable", "failed")
        result["unavailable_error"] = next(item["error"] for item in unavailable["instances"] if item["name"] == "js-unavailable")
        result["c1_initial_states"] = {
            item["name"]: item["state"]
            for item in snap_c1["instances"]
            if item["name"] in ("js-base", "js-mid", "js-greeter", "kv")
        }
        greeter_bindings_before = next(i["bindings"] for i in snap_c1["instances"] if i["name"] == "js-greeter")

        probes1 = await wait_probe_count(1)
        result["c2_three_way_greet"] = probes1[0]["data"]

        # C2 Step 2: Hot-replace Rust kv-mem with Python kv-py and verify JS plugin auto-rebinds & preserves state!
        installed_ref = await manage.invoke("cordis.manage@2.0", "install", [KV_V2])
        ticket = await manage.invoke("cordis.manage@2.0", "replace", ["kv", installed_ref])
        replace_outcome = await wait_ticket(manage, ticket["id"])
        result["c2_kv_replace"] = replace_outcome
        snap_after_replace = await wait_instance_state(rt, "js-greeter", "active", old_bindings=greeter_bindings_before)
        greeter_bindings_after = next(i["bindings"] for i in snap_after_replace["instances"] if i["name"] == "js-greeter")
        result["c2_greeter_bindings"] = [greeter_bindings_before, greeter_bindings_after]

        probes2 = await wait_probe_count(2)
        result["c2_read_after_kv_swap"] = probes2[1]["data"]

        config_ticket = await manage.invoke("cordis.manage@2.0", "configure", ["js-base", {"fail_start": True}])
        result["rejected_start"] = await wait_ticket(manage, config_ticket["id"])
        await wait_instance_state(rt, "js-base", "active")

        # C1 Step 3: Remove js-base -> verify js-mid & js-greeter unwind LIFO and become pending!
        rm_ticket = await manage.invoke("cordis.manage@2.0", "remove", ["js-base"])
        rm_outcome = await wait_ticket(manage, rm_ticket["id"])
        result["c1_remove_base"] = rm_outcome
        snap_after_remove = await wait_instance_state(rt, "js-mid", "pending")
        result["c1_states_after_remove"] = {
            item["name"]: item["state"]
            for item in snap_after_remove["instances"]
            if item["name"] in ("js-base", "js-mid", "js-greeter")
        }

        # C2 Step 4: Parent JS plugin stays running while ONLY its JS child plugin withdraws compat.child-svc@1.0!
        await wait_instance_state(rt, "js-parent", "active")
        await wait_instance_state(rt, "py-child-consumer", "active")
        parent_ctrl = await ctx.get("compat.parent-ctrl@1.0", wit)
        try:
            rebound = await parent_ctrl.invoke("compat.parent-ctrl@1.0", "replace_child", [])
            for _ in range(200):
                if child_consumer_log.exists() and "active:child-C" in child_consumer_log.read_text(encoding="utf-8").splitlines():
                    break
                await asyncio.sleep(0.05)
            else:
                raise RuntimeError("Python 未收到重入登记的 child-C")
            drop_res = await parent_ctrl.invoke("compat.parent-ctrl@1.0", "drop_child", [])
            export_error = await parent_ctrl.invoke("compat.parent-ctrl@1.0", "rejected_export", [])
            effect_error = await parent_ctrl.invoke("compat.parent-ctrl@1.0", "rejected_effect", [])
            parent_status = await parent_ctrl.invoke("compat.parent-ctrl@1.0", "status", [])
        finally:
            parent_ctrl.close()
        snap_child_withdrawn = await wait_instance_state(rt, "py-child-consumer", "pending")
        result["c2_child_withdraw"] = {
            "drop_result": drop_res,
            "local_rebind": rebound,
            "export_error": export_error,
            "effect_error": effect_error,
            "parent_status": parent_status,
            "js_parent_state": next(i["state"] for i in snap_child_withdrawn["instances"] if i["name"] == "js-parent"),
            "py_child_consumer_state": next(i["state"] for i in snap_child_withdrawn["instances"] if i["name"] == "py-child-consumer"),
            "consumer_log": child_consumer_log.read_text(encoding="utf-8").strip().splitlines() if child_consumer_log.exists() else [],
        }
        result["ok"] = True
    except Exception as err:
        result["ok"] = False
        result["error"] = repr(err)
    finally:
        rt.close()
        manage.close()
        tmp = REPORT.with_suffix(".tmp")
        tmp.write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding="utf-8")
        tmp.replace(REPORT)

async def apply_driver(ctx, config):
    await ctx.task(lambda: run_driver(ctx), "e3-driver")

run(
    "py-bridge",
    [
        Component(name="py-echo", provides=["py.echo@1.0"], apply=apply_echo),
        Component(name="py-probe", inject={"compat.greeter@1.0": True}, apply=apply_probe),
        Component(name="py-child-consumer", inject={"compat.child-svc@1.0": True}, apply=apply_child_consumer),
        Component(
            name="driver",
            inject={"cordis.runtime@1.3": True, "cordis.manage@2.0": True, "compat.parent-ctrl@1.0": True},
            apply=apply_driver,
        ),
    ],
    version="0.1.0",
)
`,
    );

    fs.writeFileSync(
        path.join(work, "cordis.toml"),
        `format_version = 2
requires_core = ">=0.1.10,<0.2.0"

[runtime]
plugin_dir = ".cordis/plugins"
source_dirs = ["plugins"]
invoke_timeout_ms = 30000

[instance.kv]
plugin = ${JSON.stringify(kvLibName)}
component = "kv-store"

[instance.py-echo]
plugin = "py-bridge"
component = "py-echo"

[instance.js-base]
plugin = "compat-js"
component = "js-base"

[instance.js-mid]
plugin = "compat-js"
component = "js-mid"

[instance.js-greeter]
plugin = "compat-js"
component = "js-greeter"

[instance.js-parent]
plugin = "compat-js"
component = "js-parent"

[instance.js-unavailable]
plugin = "compat-js"
component = "js-unavailable"

[instance.py-child-consumer]
plugin = "py-bridge"
component = "py-child-consumer"

[instance.py-probe]
plugin = "py-bridge"
component = "py-probe"

[instance.driver]
plugin = "py-bridge"
component = "driver"
grants = { "cordis.manage@2" = ["install", "replace", "remove", "configure"] }
`,
    );

    const stdoutPath = path.join(work, "core.stdout.log");
    const stderrPath = path.join(work, "core.stderr.log");
    const coreBin = path.join(work, "bin", path.basename(bins.cordis));
    const child = spawn(coreBin, ["run"], {
        cwd: work,
        stdio: ["ignore", fs.openSync(stdoutPath, "w"), fs.openSync(stderrPath, "w")],
    });

    try {
        await waitForFile(reportPath, child, stderrPath, 45000);
        const report = JSON.parse(fs.readFileSync(reportPath, "utf8"));
        assert.equal(report.ok, true, `E3 E2E failed: ${JSON.stringify(report, null, 2)}`);
        assert.match(JSON.stringify(report.unavailable_error), /not-installed\.mjs/);

        // Verify C1: all 3 JS instances active initially
        assert.deepEqual(report.c1_initial_states, {
            kv: "active",
            "js-base": "active",
            "js-mid": "active",
            "js-greeter": "active",
        });

        // Verify C2: 3-way cross-language call (Python -> JS -> Python + Rust kv-mem + JS mid)
        assert.equal(report.c2_three_way_greet.epoch, 1);
        assert.equal(report.c2_three_way_greet.echoed, "py-echo:hi cordis");
        assert.equal(report.c2_three_way_greet.midVal, "mid->base-ok");
        assert.equal(report.c2_three_way_greet.kvRoundtrip, "from-js:cordis");

        // Verify C2: Rust kv-mem -> Python kv-py hot-replace causes JS greeter to rebind (epoch 1 -> 2) and preserve KV state!
        assert.equal(report.c2_kv_replace.state, "succeeded");
        assert.notDeepEqual(report.c2_greeter_bindings[0], report.c2_greeter_bindings[1]);
        assert.equal(report.c2_read_after_kv_swap.epoch, 2);
        assert.equal(report.c2_read_after_kv_swap.value, "from-js:cordis");
        assert.ok(["rejected", "restored"].includes(report.rejected_start.state),
            JSON.stringify(report.rejected_start));
        assert.match(report.rejected_start.error, /base startup rejected/);

        // Verify C1: Removing js-base causes js-mid & js-greeter to enter pending and unwind LIFO effects
        assert.equal(report.c1_remove_base.state, "succeeded");
        assert.equal(report.c1_states_after_remove["js-mid"], "pending");
        assert.equal(report.c1_states_after_remove["js-greeter"], "pending");

        const lifoLines = fs.readFileSync(lifoLogPath, "utf8").trim().split(/\r?\n/);
        const dispose2Idx = lifoLines.indexOf("mid:dispose-2");
        const dispose1Idx = lifoLines.indexOf("mid:dispose-1");
        assert.ok(dispose2Idx !== -1 && dispose1Idx !== -1 && dispose2Idx < dispose1Idx,
            `Expected strict LIFO disposal (mid:dispose-2 before mid:dispose-1), got:\n${lifoLines.join("\n")}`);
        assert.ok(lifoLines.includes("greeter:dispose-epoch-1"), "Old JS epoch effect must unwind on Rust kv hot-replace");
        assert.ok(lifoLines.includes("greeter:init-epoch-2"), "New JS epoch must initialize after Rust kv hot-replace");

        // 子作用域的迟到回调与无效导出均保留父组件及同宿主连接。
        assert.equal(report.c2_child_withdraw.drop_result, "child-dropped");
        assert.equal(report.c2_child_withdraw.local_rebind, "child-C");
        assert.equal(report.c2_child_withdraw.parent_status, "parent-running");
        assert.equal(report.c2_child_withdraw.js_parent_state, "active");
        assert.equal(report.c2_child_withdraw.py_child_consumer_state, "pending");
        assert.match(report.c2_child_withdraw.export_error, /提供接口需要在组件描述符中声明/);
        assert.equal(report.c2_child_withdraw.effect_error, "child effect rejected");
        const observed = report.c2_child_withdraw.consumer_log;
        assert.equal(observed[0], "active:child-B");
        assert.ok(observed.includes("active:child-C"));
        assert.equal(observed.at(-1), "withdrawn");
        assert.ok(!observed.includes("active:late"));

        console.log("E3_COMPAT_E2E_OK", JSON.stringify({
            c1_initial_states: report.c1_initial_states,
            c2_three_way_greet: report.c2_three_way_greet,
            c2_read_after_kv_swap: report.c2_read_after_kv_swap,
            rejected_start: report.rejected_start,
            c1_states_after_remove: report.c1_states_after_remove,
            c2_child_withdraw: report.c2_child_withdraw,
            lifo_trace: lifoLines,
        }));
    } finally {
        if (child.exitCode === null) {
            child.kill(IS_WIN ? undefined : "SIGTERM");
            await new Promise((r) => child.once("exit", r));
        }
        fs.rmSync(work, { recursive: true, force: true });
    }
}

runE3Verification().catch((err) => {
    console.error(err);
    process.exit(1);
});
