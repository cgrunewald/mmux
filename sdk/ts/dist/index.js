// mmux plugin SDK (TypeScript). A thin typed wrapper over JSON-RPC 2.0 on stdio
// with LSP `Content-Length` framing (design §10). Mirrors crates/mmux-plugin-sdk.
import { AsyncLocalStorage } from "node:async_hooks";
// ------------------------------------------------------------------ framing
const MAX_BODY = 64 * 1024 * 1024;
/** Frame one JSON message: `Content-Length: N\r\n\r\n<utf-8 body>`. */
export function encode(msg) {
    const body = Buffer.from(JSON.stringify(msg), "utf8");
    return Buffer.concat([Buffer.from(`Content-Length: ${body.length}\r\n\r\n`, "ascii"), body]);
}
/** Incremental decoder: feed chunks, get whole parsed messages back. */
export class Decoder {
    buf = Buffer.alloc(0);
    push(chunk) {
        this.buf = Buffer.concat([this.buf, typeof chunk === "string" ? Buffer.from(chunk, "utf8") : chunk]);
        const out = [];
        for (;;) {
            const end = this.buf.indexOf("\r\n\r\n");
            if (end < 0) {
                if (this.buf.length > 8192)
                    throw new Error("header too long");
                return out;
            }
            let len = -1;
            for (const line of this.buf.subarray(0, end).toString("ascii").split("\r\n")) {
                const i = line.indexOf(":");
                if (i < 0)
                    throw new Error(`bad header: ${line}`);
                if (line.slice(0, i).trim().toLowerCase() === "content-length") {
                    const v = line.slice(i + 1).trim();
                    if (!/^\d+$/.test(v))
                        throw new Error(`bad Content-Length: ${v}`);
                    len = Number(v);
                }
            }
            if (len < 0)
                throw new Error("missing Content-Length header");
            if (len > MAX_BODY)
                throw new Error(`body too large: ${len}`);
            const start = end + 4;
            if (this.buf.length < start + len)
                return out;
            out.push(JSON.parse(this.buf.subarray(start, start + len).toString("utf8")));
            this.buf = this.buf.subarray(start + len);
        }
    }
}
// ----------------------------------------------------------------- JSON-RPC
export const ErrorCodes = {
    ParseError: -32700,
    InvalidRequest: -32600,
    MethodNotFound: -32601,
    InvalidParams: -32602,
    Internal: -32603,
    PermissionDenied: -32001,
    Timeout: -32002,
    NotFound: -32003,
    Busy: -32004,
};
export class RpcError extends Error {
    code;
    data;
    constructor(code, message, data) {
        super(message);
        this.code = code;
        this.data = data;
        this.name = "RpcError";
    }
}
// ----------------------------------------------------------------- protocol
export const API_VERSION = 1;
// ---------------------------------------------------------------------- bus
// docs/relay.html "Plugin bus". Signals arrive as `event{topic:"bus.message", data: BusMsg}`
// (manifest `activation = ["signal:<pattern>"]`); requests as `bus.request{msg}`
// (manifest `[bus] serve = ["<pattern>"]`); `publish` needs the `bus.publish` permission.
/** `event` topic that carries a bus signal. */
export const BUS_MESSAGE_TOPIC = "bus.message";
/** `hops` of the bus message whose handler is running (follows its awaits). */
const busHops = new AsyncLocalStorage();
/**
 * Bus pattern match (same grammar as the daemon): segments are literal, `*`
 * (exactly one segment) or a final `**` (one or more remaining segments).
 */
export function busTopicMatches(pattern, topic) {
    const p = pattern.split(".");
    const t = topic.split(".");
    for (let i = 0; i < p.length; i++) {
        if (p[i] === "**" && i === p.length - 1)
            return t.length > i;
        if (i >= t.length)
            return false;
        if (p[i] !== "*" && p[i] !== t[i])
            return false;
    }
    return p.length === t.length;
}
/** [literal segments, total segments]: higher wins when several serve patterns match. */
export function patternSpecificity(pattern) {
    const segs = pattern.split(".");
    return [segs.filter((s) => s !== "*" && s !== "**").length, segs.length];
}
/** Topic pattern: exact, `prefix.*`, or `*` (same rule as the host). */
export function topicMatches(pattern, topic) {
    return pattern.endsWith("*") ? topic.startsWith(pattern.slice(0, -1)) : pattern === topic;
}
export class Plugin {
    commands = new Map();
    views = new Map();
    events = [];
    signals = [];
    serves = [];
    initHook;
    pending = new Map();
    nextId = 0;
    out;
    /** Set once `initialize` arrives. */
    init;
    command(id, h) {
        this.commands.set(id, h);
        return this;
    }
    view(id, h) {
        this.views.set(id, h);
        return this;
    }
    /** Subscribe to topics matching `pattern` and handle them. */
    onEvent(pattern, h) {
        this.events.push([pattern, h]);
        return this;
    }
    /** Handle bus signals whose topic matches `pattern` (bus grammar). */
    onSignal(pattern, h) {
        this.signals.push([pattern, h]);
        return this;
    }
    /**
     * Answer bus requests whose topic matches `pattern` (bus grammar; the most
     * specific match wins). The return value is the reply; a throw is the error.
     */
    serve(pattern, h) {
        this.serves.push([pattern, h]);
        return this;
    }
    /** Runs during `initialize`; throwing fails the handshake. */
    onInitialize(h) {
        this.initHook = h;
        return this;
    }
    // ---- plugin -> host
    /** Call a host method (any daemon method your permissions allow). */
    call(method, params = {}) {
        const id = ++this.nextId;
        return new Promise((resolve, reject) => {
            this.pending.set(id, { resolve: resolve, reject });
            this.send({ jsonrpc: "2.0", id, method, params });
        });
    }
    notify(level, text) {
        this.send({ jsonrpc: "2.0", method: "notify", params: { level, text } });
    }
    viewUpdate(id) {
        this.send({ jsonrpc: "2.0", method: "view.update", params: { id } });
    }
    async decorate(pane, badge) {
        await this.call("pane.decorate", { pane, badge });
    }
    async subscribe(topics) {
        await this.call("subscribe", { topics });
    }
    /** Publish on the bus (needs `bus.publish`). `{kind: "request", to}` resolves with the reply in `reply`. */
    publish(topic, data = null, opts = {}) {
        const hops = Math.max(opts.hops ?? 0, busHops.getStore() ?? 0);
        return this.call("bus.publish", hops > 0 ? { topic, data, ...opts, hops } : { topic, data, ...opts });
    }
    readFile(path) {
        return this.call("fs.read", { path });
    }
    // ---- serving
    send(m) {
        if (!this.out)
            throw new Error("plugin is not running");
        this.out.write(encode(m));
    }
    async dispatch(method, params) {
        switch (method) {
            case "initialize": {
                this.init = params;
                if (this.initHook)
                    await this.initHook(this.init, this);
                return { subscriptions: this.events.map(([p]) => p) };
            }
            case "command": {
                const p = { id: params?.id, args: params?.args ?? null, context: params?.context ?? {} };
                const h = this.commands.get(p.id);
                if (!h)
                    throw new RpcError(ErrorCodes.NotFound, `unknown command \`${p.id}\``);
                const r = await h(p, this);
                return r === undefined ? null : r;
            }
            case "view.render": {
                const p = { id: params?.id, context: params?.context ?? {} };
                const h = this.views.get(p.id);
                if (!h)
                    throw new RpcError(ErrorCodes.NotFound, `unknown view \`${p.id}\``);
                return await h(p, this);
            }
            case "bus.request": {
                const m = params?.msg;
                let best;
                for (const s of this.serves) {
                    if (!busTopicMatches(s[0], m?.topic ?? ""))
                        continue;
                    if (!best)
                        best = s;
                    else {
                        const [a, b] = [patternSpecificity(s[0]), patternSpecificity(best[0])];
                        if (a[0] > b[0] || (a[0] === b[0] && a[1] > b[1]))
                            best = s;
                    }
                }
                if (!best)
                    throw new RpcError(ErrorCodes.NotFound, `no handler for ${m?.topic}`);
                const serve = best[1];
                const r = await busHops.run(m?.hops ?? 0, () => serve(m, this));
                return r === undefined ? null : r;
            }
            case "shutdown":
                return null;
            default:
                throw new RpcError(ErrorCodes.MethodNotFound, `unknown method: ${method}`);
        }
    }
    async onRequest(id, method, params) {
        try {
            const result = await this.dispatch(method, params);
            this.send({ jsonrpc: "2.0", id, result });
        }
        catch (e) {
            const err = e instanceof RpcError ? e : new RpcError(ErrorCodes.Internal, String(e?.message ?? e));
            this.send({ jsonrpc: "2.0", id, error: { code: err.code, message: err.message, data: err.data } });
        }
        return method === "shutdown";
    }
    async onEventMsg(params) {
        if (params?.topic === BUS_MESSAGE_TOPIC) {
            const m = params.data;
            for (const [pat, h] of this.signals) {
                if (!busTopicMatches(pat, m?.topic ?? ""))
                    continue;
                try {
                    await busHops.run(m?.hops ?? 0, () => h(m, this));
                }
                catch (e) {
                    process.stderr.write(`signal handler for ${m.topic} failed: ${e}\n`);
                }
            }
        }
        for (const [pat, h] of this.events) {
            if (topicMatches(pat, params.topic)) {
                try {
                    await h(params, this);
                }
                catch (e) {
                    process.stderr.write(`event handler for ${params.topic} failed: ${e}\n`);
                }
            }
        }
    }
    /** Serve until `shutdown` or EOF. Resolves when done. */
    run(input = process.stdin, output = process.stdout) {
        this.out = output;
        const dec = new Decoder();
        return new Promise((resolve) => {
            let done = false;
            const finish = () => {
                if (done)
                    return;
                done = true;
                input.removeListener("data", onData);
                for (const p of this.pending.values())
                    p.reject(new RpcError(ErrorCodes.Internal, "host closed the connection"));
                this.pending.clear();
                resolve();
            };
            const onData = (chunk) => {
                let msgs;
                try {
                    msgs = dec.push(chunk);
                }
                catch (e) {
                    process.stderr.write(`framing error: ${e}\n`);
                    finish();
                    return;
                }
                for (const raw of msgs) {
                    const m = raw;
                    if (m?.jsonrpc !== "2.0")
                        continue;
                    if (typeof m.method === "string" && m.id !== undefined && m.id !== null) {
                        void this.onRequest(m.id, m.method, m.params).then((stop) => stop && finish());
                    }
                    else if (typeof m.method === "string") {
                        if (m.method === "event")
                            void this.onEventMsg(m.params);
                        else if (m.method === "exit")
                            finish();
                    }
                    else if (m.id !== undefined && m.id !== null) {
                        const p = this.pending.get(m.id);
                        if (!p)
                            continue;
                        this.pending.delete(m.id);
                        if (m.error)
                            p.reject(new RpcError(m.error.code, m.error.message, m.error.data));
                        else
                            p.resolve(m.result ?? null);
                    }
                }
            };
            input.on("data", onData);
            input.once("end", finish);
            input.once("close", finish);
        });
    }
}
