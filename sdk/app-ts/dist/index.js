// @mmux/app-sdk: the TypeScript SDK for mmux fleet app services (harness/apps/CONTRACTS.md §7.4).
// A service talks to its daemon over the per-instance app socket ($MMUX_APP_SOCKET): JSON-RPC 2.0
// with LSP `Content-Length` framing (§7.2). Mirrors crates/mmux-app-sdk.
//
// f01c: `Client` (socket + framing + calls + notifications) and `parseDuration` are real; every
// `App` method throws `not implemented` until f32 fills it (`// stub: f32`).
import * as net from "node:net";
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
// ------------------------------------------------------------------- errors
/** JSON-RPC codes the daemon uses (mmux_proto::ErrorCode). */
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
    RelayDown: -32005,
};
/** A failed call: `code`, and `data.reason` for fleet failures (CONTRACTS §13). */
export class RpcError extends Error {
    code;
    data;
    constructor(code, message, data) {
        super(message);
        this.code = code;
        this.data = data;
        this.name = "RpcError";
    }
    /** `data.reason` (`no_instance`, `denied`, `grant_missing`, …), if any. */
    get reason() {
        const d = this.data;
        return typeof d?.reason === "string" ? d.reason : undefined;
    }
    /** `request` retries these with the same key. */
    get retryable() {
        return this.code === ErrorCodes.RelayDown || this.code === ErrorCodes.Timeout || this.code === ErrorCodes.Busy;
    }
}
function notImplemented() {
    throw new RpcError(ErrorCodes.Internal, "not implemented (f32)");
}
/** JSON-RPC 2.0 over a unix socket with Content-Length framing. Real (f01c). */
export class Client {
    sock;
    nextId = 1;
    pending = new Map();
    handlers = [];
    dec = new Decoder();
    closed = false;
    constructor(sock) {
        this.sock = sock;
        sock.on("data", (chunk) => {
            let msgs;
            try {
                msgs = this.dec.push(chunk);
            }
            catch (e) {
                this.fail(new RpcError(ErrorCodes.ParseError, `app socket: ${e.message}`));
                sock.destroy();
                return;
            }
            for (const m of msgs)
                this.dispatch(m);
        });
        sock.on("close", () => this.fail(new RpcError(ErrorCodes.RelayDown, "app socket closed")));
        sock.on("error", () => { }); // `close` follows
    }
    /** Connect to `path` (default `$MMUX_APP_SOCKET`). */
    static connect(path = process.env.MMUX_APP_SOCKET) {
        if (!path)
            return Promise.reject(new RpcError(ErrorCodes.InvalidParams, "MMUX_APP_SOCKET is not set"));
        return new Promise((resolve, reject) => {
            const s = net.createConnection(path);
            s.once("connect", () => {
                s.removeListener("error", reject);
                resolve(new Client(s));
            });
            s.once("error", reject);
        });
    }
    get isClosed() {
        return this.closed;
    }
    /** Call `method`; resolves with `result`, rejects with an `RpcError`. */
    call(method, params = {}, opts = {}) {
        if (this.closed)
            return Promise.reject(new RpcError(ErrorCodes.RelayDown, "app socket closed"));
        const id = this.nextId++;
        return new Promise((resolve, reject) => {
            const p = {
                resolve: resolve,
                reject,
            };
            if (opts.timeoutMs !== undefined) {
                p.timer = setTimeout(() => {
                    this.pending.delete(id);
                    reject(new RpcError(ErrorCodes.Timeout, `${method}: timed out after ${opts.timeoutMs} ms`));
                }, opts.timeoutMs);
            }
            this.pending.set(id, p);
            this.sock.write(encode({ jsonrpc: "2.0", id, method, params }));
        });
    }
    /** Send a notification (no reply). */
    notify(method, params = {}) {
        if (this.closed)
            throw new RpcError(ErrorCodes.RelayDown, "app socket closed");
        this.sock.write(encode({ jsonrpc: "2.0", method, params }));
    }
    /** Daemon → service notifications (`bus.request`, `bus.signal`, `kv.changed`, `stream.incoming`). */
    onNotification(h) {
        this.handlers.push(h);
        return () => {
            this.handlers = this.handlers.filter((x) => x !== h);
        };
    }
    close() {
        this.sock.end();
    }
    dispatch(m) {
        if (m.method !== undefined && (m.id === undefined || m.id === null)) {
            for (const h of this.handlers)
                h(m.method, m.params);
            return;
        }
        if (typeof m.id !== "number")
            return;
        const p = this.pending.get(m.id);
        if (!p)
            return;
        this.pending.delete(m.id);
        if (p.timer)
            clearTimeout(p.timer);
        if (m.error)
            p.reject(new RpcError(m.error.code, m.error.message, m.error.data));
        else
            p.resolve(m.result ?? null);
    }
    fail(e) {
        if (this.closed)
            return;
        this.closed = true;
        for (const [, p] of this.pending) {
            if (p.timer)
                clearTimeout(p.timer);
            p.reject(e);
        }
        this.pending.clear();
    }
}
/** `"250ms"`, `"30s"`, `"5m"`, `"1h"`, a bare number string, or a number → ms; undefined if bad. */
export function parseDuration(d) {
    if (typeof d === "number")
        return Number.isFinite(d) && d >= 0 ? d : undefined;
    const m = /^\s*(\d+)\s*(ms|s|m|h)?\s*$/.exec(d);
    if (!m)
        return undefined;
    const n = Number(m[1]);
    return n * ({ ms: 1, s: 1_000, m: 60_000, h: 3_600_000 }[m[2] ?? "ms"] ?? 1);
}
// ---------------------------------------------------------------------- App
/** SDK name sent in `app.hello`. */
export const SDK_NAME = "ts";
/** One service instance (`new App()` reads `MMUX_*` from the environment, §7.1). */
export class App {
    app;
    node;
    role;
    version;
    socketPath;
    /** `[config]` values from `app.hello` (empty until f32 connects). */
    config = {};
    constructor(env = process.env) {
        this.app = env.MMUX_APP ?? "";
        this.node = env.MMUX_NODE ?? "";
        this.role = env.MMUX_ROLE ?? "";
        this.version = env.MMUX_APP_VERSION ?? "";
        this.socketPath = env.MMUX_APP_SOCKET;
    }
    async request(target, topic, data, opts) {
        void [target, topic, data, opts];
        return notImplemented(); // stub: f32
    }
    async signal(target, topic, data, opts) {
        void [target, topic, data, opts];
        return notImplemented(); // stub: f32
    }
    async serve(pattern, handler) {
        void [pattern, handler];
        return notImplemented(); // stub: f32
    }
    async on(pattern, handler) {
        void [pattern, handler];
        return notImplemented(); // stub: f32
    }
    keepAlive(target, topic, data, every) {
        void [target, topic, data, every];
        return notImplemented(); // stub: f32
    }
    newKey() {
        return notImplemented(); // stub: f32
    }
    get kv() {
        return notImplemented(); // stub: f32
    }
    get fleetKv() {
        return notImplemented(); // stub: f32
    }
    queue(name) {
        void name;
        return notImplemented(); // stub: f32
    }
    get panes() {
        return notImplemented(); // stub: f32
    }
    get agents() {
        return notImplemented(); // stub: f32
    }
    get secrets() {
        return notImplemented(); // stub: f32
    }
    get streams() {
        return notImplemented(); // stub: f32
    }
    /** Run `fn` forever (errors are logged, then it runs again after a backoff). */
    async loop(fn) {
        void fn;
        return notImplemented(); // stub: f32
    }
    async sleep(d) {
        void d;
        return notImplemented(); // stub: f32
    }
    async log(level, msg) {
        void [level, msg];
        return notImplemented(); // stub: f32
    }
}
