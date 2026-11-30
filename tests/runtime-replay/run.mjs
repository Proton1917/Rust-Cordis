import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "../..");
const upstream = path.join(root, "cordis");
const pin = "261c5fdae6edb54e7ed4f071024f530acd18903b";
const git = (...args) => execFileSync("git", ["-C", upstream, ...args], { encoding: "utf8" });
assert.equal(git("rev-parse", "HEAD").trim(), pin, "上游版本与对照基线有差异");
git("diff", "--quiet", pin, "--", "packages/core/src");
const sdkRequire = createRequire(new URL("../../sdks/typescript/cordis-web/package.json", import.meta.url));
const { build } = sdkRequire("esbuild");
const bundled = await build({
    entryPoints: [path.join(upstream, "packages/core/src/index.ts")],
    nodePaths: [path.join(here, "node_modules")],
    bundle: true, platform: "node", format: "esm", write: false,
});
const { Context } = await import("data:text/javascript;base64," + Buffer.from(bundled.outputFiles[0].contents).toString("base64"));

const evidence = path.join(root, "target/test-evidence");
mkdirSync(evidence, { recursive: true });
const run = mkdtempSync(path.join(evidence, "tool-event-replay-"));
const directory = path.join(run, "files");
mkdirSync(directory);
const value = "replacement online\n";
writeFileSync(path.join(directory, "available.txt"), value);
const lateSuccess = process.argv.includes("--late-success");
const firstFile = lateSuccess ? "available.txt" : "missing.txt";
const secondFile = lateSuccess ? "missing.txt" : "available.txt";
const success = { ok: value };
const missing = { error: "ENOENT" };
const steps = [
    { op: "mount" },
    { op: "start", id: "first", file: firstFile },
    { op: "replace" },
    { op: "probe" },
    { op: "start", id: "second", file: secondFile },
    { op: "reply", id: "second" },
    { op: "reply", id: "first" },
    { op: "probe" },
    { op: "unmount" },
    { op: "probe" },
    { op: "start", id: "after-unmount", file: "available.txt" },
];

async function recordUpstream(checkpoints) {
    const ctx = new Context();
    const pending = new Map();
    const calls = new Map();
    const events = [];
    ctx.provide("files", {
        read(owner, id, file) {
            events.push(["request", owner, id, "read", file]);
            assert.ok(!pending.has(id), `重复的工具调用 ${id}`);
            let outcome;
            try {
                outcome = { ok: readFileSync(path.join(directory, file), "utf8") };
            } catch (error) {
                if (error.code !== "ENOENT") throw error;
                outcome = { error: error.code };
            }
            const gate = Promise.withResolvers();
            pending.set(id, { gate, outcome });
            return gate.promise;
        },
    });
    const reader = owner => ({
        inject: ["files"],
        apply(view) {
            const files = view.get("files");
            view.on("probe", () => { events.push(["listener", owner]); });
            view.on("tool-call", async (id, file) => {
                try { return await files.read(owner, id, file); }
                finally { events.push(["handled", owner, id]); }
            });
            view.effect(() => () => { events.push(["clean", owner]); });
            events.push(["active", owner]);
        },
    });
    const old = reader("old");
    const next = reader("new");
    let fiber;
    try {
        for (const step of steps) {
            switch (step.op) {
                case "mount":
                    fiber = await ctx.use(old);
                    break;
                case "start": {
                    const { id, file } = step;
                    const call = ctx.serial("tool-call", id, file).then(
                        result => events.push(["caller", id, { ok: result ?? null }]),
                        error => events.push(["caller", id, { error: error.message }]),
                    );
                    calls.set(id, call);
                    if (!pending.has(id)) await call;
                    break;
                }
                case "replace":
                    ctx.registry.replace(old, next);
                    await fiber.await();
                    break;
                case "reply": {
                    const receipt = pending.get(step.id);
                    assert.ok(receipt, `工具未收到请求 ${step.id}`);
                    pending.delete(step.id);
                    step.outcome = receipt.outcome;
                    if ("error" in step.outcome) receipt.gate.reject(new Error(step.outcome.error));
                    else receipt.gate.resolve(step.outcome.ok);
                    await calls.get(step.id);
                    break;
                }
                case "probe":
                    ctx.emit("probe");
                    break;
                case "unmount":
                    await fiber.dispose();
                    break;
            }
            checkpoints.push(events.splice(0));
        }
    } finally {
        await ctx.fiber.dispose();
    }
}

const expected = [
    [["active", "old"]],
    [["request", "old", "first", "read", firstFile]],
    [["clean", "old"], ["active", "new"]],
    [["listener", "new"]],
    [["request", "new", "second", "read", secondFile]],
    [["handled", "new", "second"], ["caller", "second", lateSuccess ? missing : success]],
    [["handled", "old", "first"], ["caller", "first", lateSuccess ? success : missing]],
    [["listener", "new"]],
    [["clean", "new"]],
    [],
    [["caller", "after-unmount", { ok: null }]],
];
const epoch = new Map([
    [5, [["admitted", "new"]]],
    [6, [["rejected", "old", "cannot create effect on inactive context"]]],
    [7, [["heard", "new"]]],
]);
const report = { scenario: lateSuccess ? "late-success" : "late-error", upstreamRevision: pin, steps, upstream: [], rust: [], passed: false };
try {
    await recordUpstream(report.upstream);
    const child = spawnSync("cargo", [
        "run", "--quiet", "--locked", "-p", "cordis-testkit", "--example", "tool_event_replay",
    ], { cwd: root, input: JSON.stringify(steps), encoding: "utf8" });
    if (child.error) throw child.error;
    report.rust = child.stdout.trim().split(/\r?\n/).filter(Boolean).map(line => JSON.parse(line));
    if (child.status !== 0) report.rustFailure = child.stderr || child.signal;
    for (const [i, step] of steps.entries()) {
        const checkpoint = `第 ${i + 1} 步 ${JSON.stringify(step)}`;
        assert.ok(report.rust[i], `${checkpoint} Rust 观察缺失\n${report.rustFailure ?? ""}`);
        assert.deepEqual(report.rust[i].shared, report.upstream[i], `${checkpoint} 两个运行时的观察有差异`);
        assert.deepEqual(report.upstream[i], expected[i], `${checkpoint} 共同契约`);
        assert.deepEqual(report.rust[i].epoch, epoch.get(i) ?? [], `${checkpoint} Rust 加载代契约`);
    }
    assert.equal(child.status, 0, report.rustFailure);
    assert.equal(report.rust.length, steps.length);
    report.passed = true;
} catch (error) {
    report.failure = error.message;
    throw error;
} finally {
    const output = path.join(run, "trace.json");
    writeFileSync(output, JSON.stringify(report, null, 2) + "\n");
    rmSync(directory, { recursive: true });
    console.log(`${report.passed ? "PASS" : "FAIL"} ${output}`);
}
