import assert from "node:assert/strict";
import { setImmediate as nextTurn } from "node:timers/promises";
import { Context } from "../hosts/cordis-compat-node/src/cordis.mjs";

for (const cancelFirst of [false, true]) {
    for (const rejected of [false, true]) {
        const root = new Context();
        const actions = [];
        const failure = new Error("initialization failed");
        const pending = Promise.withResolvers();
        root.plugin(ctx => ctx.provide("sibling", { ping: () => "alive" }));
        const plugin = root.plugin(ctx => {
            ctx.on("internal/error", async function (reason) {
                actions.push(this === ctx && reason === failure ? "error" : "wrong-error");
                throw new Error("listener failed");
            });
            const cancel = ctx.effect(() => pending.promise);
            if (cancelFirst) cancel();
        });
        if (rejected) pending.reject(failure);
        else pending.resolve(() => { actions.push("cleanup"); });
        await nextTurn();
        const early = actions.splice(0);
        await plugin.disposeAsync();
        assert.equal(root.sibling.ping(), "alive");
        await root.disposeAsync();
        console.log([cancelFirst, rejected, early.join(","), actions.join(",")].join("|"));
    }
}
