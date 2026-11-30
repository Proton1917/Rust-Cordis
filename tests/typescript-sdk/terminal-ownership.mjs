import assert from "node:assert/strict";
import {EventEmitter, once} from "node:events";
import {closeSync, fstatSync, openSync} from "node:fs";
import {PassThrough} from "node:stream";
import {test} from "node:test";
import {setTimeout as delay} from "node:timers/promises";
import "../../sdks/typescript/cordis-sdk/dist/node.js";
import {Service} from "../../sdks/typescript/cordis-sdk/dist/bindings.js";
import {OwnedResource} from "../../sdks/typescript/cordis-sdk/dist/resources.js";
import {Runtime, withSignal} from "../../sdks/typescript/cordis-sdk/dist/runtime.js";
import {fields} from "../../sdks/typescript/cordis-sdk/dist/types.js";
import {Tagged} from "../../sdks/typescript/cordis-sdk/dist/wit.js";

function fixture(limits = {}) {
    const input = new PassThrough();
    const output = {write(_bytes, done) { queueMicrotask(() => done()); }};
    const runtime = new Runtime("terminal-test", "1", [], input, output, limits);
    const serving = runtime.connection.serve().then(() => undefined, error => error);
    const frame = message => {
        const bytes = runtime.connection.encoder.encode(message);
        const header = Buffer.alloc(4);
        header.writeUInt32BE(bytes.length);
        return Buffer.concat([header, bytes]);
    };
    const reply = (id, result) => frame({response: {id, result}});
    return {runtime, input, reply, async close() {
        input.end();
        const error = await serving;
        if (error) assert.equal(error.code, 6);
    }};
}

test("same-chunk duplicate responses release the unclaimed payload", async () => {
    const f = fixture();
    try {
        const result = f.runtime.connection.request("probe", {});
        f.input.write(Buffer.concat([
            f.reply(1n, {ok: {value: 1, refs: [11n]}}),
            f.reply(1n, {ok: {value: 2, refs: [12n]}}),
        ]));
        const payload = await result;
        assert.deepEqual([...f.runtime.imports.keys()], [11n]);
        payload.close();
        assert.equal(f.runtime.imports.size, 0);
        assert.equal(f.runtime.connection.pending.size, 0);
        assert.equal(f.runtime.connection.closed, false);
    } finally { await f.close(); }
});

test("cancellation claims pending before a same-turn late response", async () => {
    const f = fixture();
    const abort = new AbortController();
    try {
        const result = withSignal(abort.signal, () => f.runtime.connection.request("probe", {}));
        const rejected = assert.rejects(result, {code: 7});
        abort.abort();
        f.input.write(f.reply(1n, {ok: {value: 1, refs: [11n]}}));
        await rejected;
        await delay(0);
        assert.equal(f.runtime.connection.pending.size, 0);
        assert.equal(f.runtime.imports.size, 0);
    } finally { await f.close(); }
});

test("cancelled call releases a late file handle and the same connection serves the next call", async t => {
    const requests = new PassThrough();
    const responses = new PassThrough();
    const delivery = new PassThrough();
    const caller = new Runtime("caller", "1", [], delivery, requests);
    const provider = new Runtime("files", "1", [], requests, responses);
    const released = new EventEmitter();
    const entered = Promise.withResolvers();
    const finish = Promise.withResolvers();
    let file;
    let closes = 0;
    class FileHandle extends OwnedResource {
        fd = openSync(new URL(import.meta.url), "r");
        size() { return fstatSync(this.fd).size; }
        close() {
            closeSync(this.fd);
            closes++;
            released.emit("close");
        }
    }
    const name = "test.files@1.0";
    const fileInterface = "test.file@1.0";
    const binding = {
        Tagged,
        SCHEMA: {services: [
            {interface: name, methods: [{name: "open"}, {name: "echo"}]},
            {interface: fileInterface, methods: [{name: "size"}]},
        ]},
        async dispatch(service, transport, _interface, method, args) {
            if (method === "open") return transport.exportResource(await service.open(), fileInterface, false);
            return service[method](...args);
        },
    };
    const object = provider.offer(new Service({
        async open() {
            entered.resolve();
            await finish.promise;
            file = new FileHandle();
            return file;
        },
        echo(value) { return value; },
    }, binding, name));
    const invoke = (method, args) => caller.connection.request("invoke", {object, method, args, refs: []});
    const serving = Promise.all([caller.connection.serve(), provider.connection.serve()]);
    try {
        // 工具接单后暂存去程控制帧，使调用方取消与提供方返回资源在传输中交错。
        const buffered = once(responses, "readable", {signal: AbortSignal.timeout(5000)});
        const abort = new AbortController();
        const call = withSignal(abort.signal, () => invoke("open", []));
        const cancelled = assert.rejects(call, {code: 7});
        await entered.promise;
        requests.cork();
        abort.abort();
        await cancelled;
        finish.resolve();
        await buffered;
        assert.ok(fstatSync(file.fd).isFile());
        const closed = once(released, "close", {signal: AbortSignal.timeout(5000)});
        requests.uncork();
        responses.pipe(delivery);
        await closed;
        assert.throws(() => fstatSync(file.fd), {code: "EBADF"});
        const next = await invoke("echo", ["still connected"]);
        try {
            assert.equal(fields(next.value).value, "still connected");
            assert.equal(closes, 1);
            t.diagnostic(`cancel=7, file=EBADF, closes=${closes}, next=${fields(next.value).value}`);
        } finally { next.close(); }
    } finally {
        finish.resolve();
        requests.uncork();
        responses.unpipe(delivery);
        requests.end();
        responses.end();
        delivery.end();
        try { await serving; }
        finally { if (file && closes === 0) file.close(); }
    }
});

test("an accepted response survives its former timeout", async () => {
    const f = fixture({timeoutMs: 10, consecutiveTimeouts: 1});
    try {
        const result = f.runtime.connection.request("probe", {});
        f.input.write(f.reply(1n, {ok: {value: 1, refs: [11n]}}));
        const payload = await result;
        await delay(20);
        assert.equal(f.runtime.connection.closed, false);
        assert.deepEqual([...f.runtime.imports.keys()], [11n]);
        payload.close();
    } finally { await f.close(); }
});

test("three remote deadline outcomes retire the connection", async () => {
    const f = fixture({consecutiveTimeouts: 3});
    try {
        for (let id = 1n; id <= 3n; id++) {
            const rejected = assert.rejects(f.runtime.connection.request("probe", {}), {code: 6});
            f.input.write(f.reply(id, {error: {code: 6, message: "remote deadline", detail: null}}));
            await rejected;
            assert.equal(f.runtime.connection.closed, id === 3n);
        }
    } finally { await f.close(); }
});

test("a timely business error resets the timeout streak", async () => {
    const f = fixture({consecutiveTimeouts: 3});
    try {
        let id = 1n;
        for (const code of [6, 1001, 6, 6]) {
            const rejected = assert.rejects(f.runtime.connection.request("probe", {}), {code});
            f.input.write(f.reply(id++, {error: {code, message: "outcome", detail: null}}));
            await rejected;
            assert.equal(f.runtime.connection.closed, false);
        }
    } finally { await f.close(); }
});
