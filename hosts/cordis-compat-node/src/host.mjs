#!/usr/bin/env node
/**
 * ADR-0050 / E3: Standalone UP/1 process host for upstream JavaScript Cordis plugins.
 *
 * Registers an ESM module hook so unmodified JS plugins writing
 *   `import { Context, Service } from 'cordis'`
 * transparently resolve to `cordis-compat-node/src/cordis.mjs`, and exposes each
 * declared JS plugin module as a real UP/1 Component controlled by Rust-cordis core.
 */

import fs from "node:fs";
import module from "node:module";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const CORDIS_SHIM_URL = pathToFileURL(path.join(HERE, "cordis.mjs")).href;

// Install synchronous ESM resolution hook so `'cordis'` resolves to our compat shim.
if (typeof module.registerHooks === "function") {
    module.registerHooks({
        resolve(specifier, context, nextResolve) {
            if (specifier === "cordis") {
                return { shortCircuit: true, url: CORDIS_SHIM_URL };
            }
            return nextResolve(specifier, context);
        },
    });
} else if (typeof module.register === "function") {
    const loaderSource = `
        export async function resolve(specifier, context, nextResolve) {
            if (specifier === "cordis") {
                return { shortCircuit: true, url: ${JSON.stringify(CORDIS_SHIM_URL)} };
            }
            return nextResolve(specifier, context);
        }
    `;
    module.register(`data:text/javascript;base64,${Buffer.from(loaderSource).toString("base64")}`);
}

const { mountCompatPlugin, resolveInterfaceName } = await import("./bridge.mjs");

async function loadCordisSdk() {
    const explicit = process.env.CORDIS_TS_SDK;
    if (explicit) {
        return await import(pathToFileURL(path.resolve(explicit)).href);
    }
    const repoSdk = path.resolve(HERE, "../../../sdks/typescript/cordis-sdk/dist/index.js");
    if (fs.existsSync(repoSdk)) {
        return await import(pathToFileURL(repoSdk).href);
    }
    return await import("cordis-sdk");
}

function parseArgs(argv) {
    let manifestPath = process.env.CORDIS_COMPAT_MANIFEST || path.resolve(process.cwd(), "compat-plugins.json");
    for (let i = 0; i < argv.length; i++) {
        if (argv[i] === "--manifest" && argv[i + 1]) {
            manifestPath = path.resolve(argv[++i]);
        }
    }
    return { manifestPath };
}

function normalizeInjectMetadata(rawInject, interfaceMap) {
    const result = {};
    if (!rawInject) return result;
    if (Array.isArray(rawInject)) {
        for (const name of rawInject) {
            result[resolveInterfaceName(name, interfaceMap)] = true;
        }
        return result;
    }
    for (const [logical, spec] of Object.entries(rawInject)) {
        const required = typeof spec === "boolean" ? spec : spec?.required !== false;
        const iface =
            typeof spec === "object" && spec?.interface
                ? spec.interface
                : resolveInterfaceName(logical, interfaceMap);
        result[iface] = required;
    }
    return result;
}

function normalizeProvidesMetadata(rawProvides, interfaceMap) {
    if (!rawProvides) return [];
    return rawProvides.map((name) => resolveInterfaceName(name, interfaceMap));
}

async function main() {
    const { manifestPath } = parseArgs(process.argv.slice(2));
    if (!fs.existsSync(manifestPath)) {
        throw new Error(`Compat manifest not found: ${manifestPath}`);
    }
    const manifestDir = path.dirname(manifestPath);
    const manifest = JSON.parse(fs.readFileSync(manifestPath, "utf8").replace(/^\uFEFF/, ""));
    const hostName = manifest.name || "cordis-compat-node";
    const hostVersion = manifest.version || "0.1.0";
    const plugins = manifest.plugins ?? [];

    const sdk = await loadCordisSdk();
    const components = [];

    for (const spec of plugins) {
        let mod;
        try {
            mod = await import(pathToFileURL(path.resolve(manifestDir, spec.entry)).href);
        } catch (cause) {
            // 具名组件的装载错误归该组件，其他入口继续完成宿主握手。
            const name = spec.name || (typeof spec.entry === "string" && path.parse(spec.entry).name);
            if (!name) throw cause;
            const failure = new Error(`组件 ${name} 的入口 ${spec.entry} 加载失败：${cause?.message ?? String(cause)}`, {cause});
            console.error(failure.message);
            components.push(sdk.defineComponent({name, async apply() { throw failure; }}));
            continue;
        }
        const exported = mod.default ?? mod;
        const interfaceMap = spec.interfaces ?? {};

        const declaredInject = spec.inject ?? exported?.inject ?? mod.inject ?? {};
        const declaredProvides = spec.provides ?? (exported?.name && exported.prototype ? [exported.name] : []);
        const componentName = spec.name || exported?.name || path.basename(entryPath, path.extname(entryPath));

        const normalizedSpec = {
            ...spec,
            name: componentName,
            inject: Array.isArray(declaredInject)
                ? Object.fromEntries(declaredInject.map((k) => [k, true]))
                : declaredInject,
            interfaces: interfaceMap,
        };

        components.push(
            sdk.defineComponent({
                name: componentName,
                inject: normalizeInjectMetadata(declaredInject, interfaceMap),
                provides: normalizeProvidesMetadata(declaredProvides, interfaceMap),
                async apply(upContext, config) {
                    await mountCompatPlugin({
                        upContext,
                        pluginModule: mod,
                        pluginSpec: normalizedSpec,
                        config,
                    });
                },
            }),
        );
    }

    await sdk.run(hostName, components, hostVersion);
}

main().catch((err) => {
    console.error(`[cordis-compat-node] fatal:`, err);
    process.exit(1);
});
