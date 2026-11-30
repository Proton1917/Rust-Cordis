import {setImmediate} from "node:timers/promises";
import {Context} from "../hosts/cordis-compat-node/src/cordis.mjs";

const ctx = new Context();
try {
    const order = [];
    ctx.on("priority", () => order.push("normal"));
    ctx.once("priority", () => order.push("priority"), {prepend: true});
    ctx.emit("priority");
    console.log("prepend|" + order.join(","));

    const during = [];
    ctx.on("update", () => { during.push("first"); release(); });
    const release = ctx.on("update", () => during.push("withdrawn"));
    ctx.emit("update");
    console.log("remove|" + during.join(","));

    const chain = [];
    for (const name of ["outer", "inner"]) {
        ctx.on("price", (value, next) => { chain.push(name); return value + next(); });
    }
    const value = ctx.waterfall("price", 2, () => { chain.push("terminal"); return 10; });
    console.log(`waterfall|${chain.join(",")}|${value}`);

    const gate = Promise.withResolvers();
    let outcome;
    ctx.on("save", () => { throw new Error("first failure"); });
    ctx.on("save", async () => { await gate.promise; throw new Error("second failure"); });
    const completion = ctx.parallel("save").then(
        () => { outcome = "ok|"; },
        error => {
            const reasons = error instanceof AggregateError ? error.errors : [error];
            outcome = error.name + "|" + reasons.map(reason => reason.message).join(",");
        },
    );
    await setImmediate();
    const early = outcome === undefined ? "pending" : "settled";
    gate.resolve();
    await completion;
    console.log(`parallel|${early}|${outcome}`);
} finally {
    await ctx.disposeAsync();
}
