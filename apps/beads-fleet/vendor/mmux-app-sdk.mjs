// @mmux/app-sdk: the TypeScript SDK for mmux fleet app services (harness/apps/CONTRACTS.md §7.4).
// A service talks to its daemon over the per-instance app socket ($MMUX_APP_SOCKET): JSON-RPC 2.0
// with LSP `Content-Length` framing (§7.2). Same surface and error codes as crates/mmux-app-sdk.
//
// One source file on purpose: `dist/index.js` is self-contained (only `node:` imports), so an app
// can vendor it as `vendor/mmux-app-sdk.mjs`. MIT. No runtime dependencies.
//
//   service ──App──► Client (unix socket, Content-Length JSON-RPC) ──► mmuxd app socket
//      request: key minted once, retried on relay_down / timeout / busy (200 ms → 5 s) until timeout
//      serve/on: patterns re-sent after every reconnect (the daemon forgets them with the conn)
//      socket closed: reconnect 200 ms → 5 s, app.hello, bus.serve, bus.on, kv.watch again
//      loop(fn): fn forever; error → log + 1 s; SIGTERM → current iteration (≤ 5 s) → exit 0
import * as net from "node:net";
import { randomBytes } from "node:crypto";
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
/** JSON-RPC codes the app socket uses (mmux_proto::fleet::appsock; f16). */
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
const KIND_OF_NUMBER = {
    [ErrorCodes.ParseError]: "invalid_params",
    [ErrorCodes.InvalidRequest]: "invalid_params",
    [ErrorCodes.MethodNotFound]: "unknown_method",
    [ErrorCodes.InvalidParams]: "invalid_params",
    [ErrorCodes.Internal]: "internal",
    [ErrorCodes.PermissionDenied]: "permission_denied",
    [ErrorCodes.Timeout]: "timeout",
    [ErrorCodes.NotFound]: "not_found",
    [ErrorCodes.Busy]: "busy",
    [ErrorCodes.RelayDown]: "relay_down",
};
const NUMBER_OF_KIND = {
    not_found: ErrorCodes.NotFound,
    invalid_params: ErrorCodes.InvalidParams,
    permission_denied: ErrorCodes.PermissionDenied,
    internal: ErrorCodes.Internal,
    busy: ErrorCodes.Busy,
    unknown_method: ErrorCodes.MethodNotFound,
    relay_down: ErrorCodes.RelayDown,
    timeout: ErrorCodes.Timeout,
};
/** A failed call: `code` (JSON-RPC number), `kind` (snake name; `data.code` wins), `reason` (§13). */
export class RpcError extends Error {
    code;
    data;
    constructor(code, message, data) {
        super(message);
        this.code = code;
        this.data = data;
        this.name = "RpcError";
    }
    /** An error to throw from a `serve` handler: `RpcError.of("not_found", "no such bead", "no_instance")`. */
    static of(kind, message, reason) {
        return new RpcError(NUMBER_OF_KIND[kind] ?? ErrorCodes.Internal, message, reason ? { code: kind, reason } : { code: kind });
    }
    /** The `ErrorCode` name: `data.code` first (f16 mapping), else from the number. */
    get kind() {
        const c = this.data?.code;
        if (typeof c === "string" && c in NUMBER_OF_KIND)
            return c;
        return KIND_OF_NUMBER[this.code] ?? "internal";
    }
    /** `data.reason` (`no_instance`, `denied`, `grant_missing`, …), if any. */
    get reason() {
        const d = this.data;
        return typeof d?.reason === "string" ? d.reason : undefined;
    }
    /** `request` retries these with the same key (CONTRACTS §7.4). */
    get retryable() {
        const k = this.kind;
        return k === "relay_down" || k === "timeout" || k === "busy";
    }
}
function asRpcError(e) {
    if (e instanceof RpcError)
        return e;
    const err = e;
    // a socket that cannot be reached is a daemon that is down
    if (err && typeof err.code === "string" && /^(ENOENT|ECONNREFUSED|ECONNRESET|EPIPE)$/.test(err.code)) {
        return new RpcError(ErrorCodes.RelayDown, `app socket: ${err.message}`);
    }
    return new RpcError(ErrorCodes.Internal, String(err?.message ?? e));
}
/** JSON-RPC 2.0 over a unix socket with Content-Length framing. */
export class Client {
    sock;
    nextId = 1;
    pending = new Map();
    handlers = [];
    closeHandlers = [];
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
    /** Runs once when the socket closes (either side). */
    onClose(cb) {
        if (this.closed)
            queueMicrotask(cb);
        else
            this.closeHandlers.push(cb);
    }
    close() {
        this.sock.end();
        this.sock.destroy();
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
        const hs = this.closeHandlers;
        this.closeHandlers = [];
        for (const h of hs)
            h();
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
function ms(d, what) {
    const v = parseDuration(d);
    if (v === undefined)
        throw new RpcError(ErrorCodes.InvalidParams, `${what}: not a duration: ${JSON.stringify(d)}`);
    return v;
}
/** Does `topic` match `pattern`? `*` = one segment, a final `**` = one or more (as the daemon). */
export function topicMatches(pattern, topic) {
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
// ---------------------------------------------------------------------- App
/** SDK name sent in `app.hello`. */
export const SDK_NAME = "ts";
export const SDK_VERSION = "0.1.0";
/** First and last backoff between retries / reconnects (CONTRACTS §7.4). */
export const BACKOFF_MS = [200, 5_000];
/** Default `request` deadline. */
export const DEFAULT_TIMEOUT_MS = 30_000;
/** `loop`: pause after a failed iteration; how long SIGTERM waits for the current one. */
export const LOOP_PAUSE_MS = 1_000;
export const STOP_GRACE_MS = 5_000;
/** The daemon caps one `agents.wait` at 1 h; `waitDone` re-asks. */
const MAX_WAIT_MS = 3_600_000;
const ULID = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
function delay(ms) {
    return new Promise((r) => setTimeout(r, Math.max(0, ms)));
}
function paneId(p) {
    return typeof p === "string" ? p : p.pane;
}
/** `MMUX_CONFIG_MAX_AGENTS=3` → `{max_agents: 3}` (JSON when it parses, else the string). */
function configFromEnv(env) {
    const out = {};
    for (const [k, v] of Object.entries(env)) {
        if (!k.startsWith("MMUX_CONFIG_") || v === undefined)
            continue;
        let val = v;
        try {
            val = JSON.parse(v);
        }
        catch {
            // a plain string
        }
        out[k.slice("MMUX_CONFIG_".length).toLowerCase()] = val;
    }
    return out;
}
/** One service instance (`new App()` reads `MMUX_*` from the environment, §7.1). */
export class App {
    /** App name (env, then `app.hello`). */
    app;
    node;
    role;
    /** Bundle sha8. */
    version;
    socketPath;
    /** `[config]` values: from `MMUX_CONFIG_*` at once, replaced by `app.hello`'s. */
    config;
    grants = [];
    cur = null;
    connecting = null;
    shut = false;
    serves = [];
    ons = [];
    watches = [];
    acceptors = new Map();
    stopping = false;
    wakers = new Set();
    looping = false;
    inIteration = false;
    signalsInstalled = false;
    exitFn;
    /** First and last backoff between retries / reconnects, ms (`AppOpts.backoff`; may be set before `ready()`). */ // f47
    backoffMs = [BACKOFF_MS[0], BACKOFF_MS[1]]; // f47
    constructor(env = process.env, opts = {}) {
        this.app = env.MMUX_APP ?? "";
        this.node = env.MMUX_NODE ?? "";
        this.role = env.MMUX_ROLE ?? "";
        this.version = env.MMUX_APP_VERSION ?? "";
        this.socketPath = env.MMUX_APP_SOCKET;
        this.config = configFromEnv(env);
        this.exitFn = opts.exit ?? ((c) => process.exit(c));
        if (opts.backoff)
            this.backoffMs = [ms(opts.backoff[0], "backoff"), ms(opts.backoff[1], "backoff")]; // f47
    }
    // ------------------------------------------------------------ connection
    /** Connect (once) and say `app.hello`; later calls reuse the connection. */
    async ready() {
        await this.client();
        return { app: this.app, role: this.role, node: this.node, version: this.version, config: this.config, grants: this.grants };
    }
    /** Is the app socket connected right now? */
    get connected() {
        return this.cur !== null && !this.cur.isClosed;
    }
    /** The connected client; (re)connects with backoff, for ever (callers bound it with `deadline`). */
    client(deadline) {
        if (this.shut)
            return Promise.reject(new RpcError(ErrorCodes.RelayDown, "app closed"));
        if (this.cur && !this.cur.isClosed)
            return Promise.resolve(this.cur);
        if (!this.socketPath)
            return Promise.reject(new RpcError(ErrorCodes.InvalidParams, "MMUX_APP_SOCKET is not set"));
        if (!this.connecting) {
            this.connecting = this.connectLoop().finally(() => {
                this.connecting = null;
            });
            this.connecting.catch(() => { });
        }
        if (deadline === undefined)
            return this.connecting;
        const left = deadline - Date.now();
        return new Promise((resolve, reject) => {
            const t = setTimeout(() => reject(new RpcError(ErrorCodes.RelayDown, "app socket unavailable")), Math.max(0, left));
            this.connecting.then((c) => {
                clearTimeout(t);
                resolve(c);
            }, (e) => {
                clearTimeout(t);
                reject(e);
            });
        });
    }
    async connectLoop() {
        let backoff = this.backoffMs[0]; // f47
        for (;;) {
            if (this.shut)
                throw new RpcError(ErrorCodes.RelayDown, "app closed");
            let c = null;
            try {
                c = await Client.connect(this.socketPath);
                const conn = c;
                c.onNotification((m, p) => this.onNotification(conn, m, p));
                const h = await c.call("app.hello", { sdk: SDK_NAME, version: SDK_VERSION }, { timeoutMs: 10_000 });
                this.app = h.app ?? this.app;
                this.role = h.role ?? this.role;
                this.node = h.node ?? this.node;
                this.version = h.version ?? this.version;
                if (h.config && typeof h.config === "object")
                    this.config = h.config;
                this.grants = Array.isArray(h.grants) ? h.grants : [];
                await this.reRegister(c);
                if (this.shut) {
                    c.close();
                    throw new RpcError(ErrorCodes.RelayDown, "app closed");
                }
                this.cur = c;
                c.onClose(() => this.lost(conn));
                return c;
            }
            catch (e) {
                c?.close();
                const err = asRpcError(e);
                if (this.shut || err.kind === "invalid_params")
                    throw err;
                await delay(backoff);
                backoff = Math.min(backoff * 2, this.backoffMs[1]); // f47
            }
        }
    }
    /** The daemon forgets `bus.serve` / `bus.on` / `kv.watch` with the connection: say them again. */
    async reRegister(c) {
        const once = async (method, params) => {
            try {
                await c.call(method, params, { timeoutMs: 10_000 });
            }
            catch (e) {
                const err = asRpcError(e);
                if (err.kind === "relay_down")
                    throw err; // the new socket died too: reconnect again
                process.stderr.write(`mmux-app-sdk: ${method}: ${err.message}\n`);
            }
        };
        if (this.serves.length)
            await once("bus.serve", { patterns: this.patterns(this.serves) });
        if (this.ons.length)
            await once("bus.on", { patterns: this.patterns(this.ons) });
        const seen = new Set();
        for (const w of this.watches) {
            const k = `${w.scope}\0${w.prefix}`;
            if (seen.has(k))
                continue;
            seen.add(k);
            await once("kv.watch", { prefix: w.prefix, scope: w.scope });
        }
    }
    patterns(hs) {
        return [...new Set(hs.map(([p]) => p))];
    }
    lost(c) {
        if (this.cur !== c)
            return;
        this.cur = null;
        // with something registered, come back without waiting for a call
        if (!this.shut && (this.serves.length || this.ons.length || this.watches.length || this.acceptors.size)) {
            this.client().catch(() => { });
        }
    }
    /** One raw app socket call (waits for a connection up to `timeout`, no retry). */
    async call(method, params = {}, opts = {}) {
        const t = opts.timeout === undefined ? undefined : ms(opts.timeout, "timeout");
        const deadline = t === undefined ? Date.now() + DEFAULT_TIMEOUT_MS : Date.now() + t;
        const c = await this.client(deadline);
        return c.call(method, params, t === undefined ? {} : { timeoutMs: Math.max(1, deadline - Date.now()) });
    }
    /** Stop: no reconnects, the socket closes, sleeps wake. */
    close() {
        this.shut = true;
        this.wake();
        this.cur?.close();
        this.cur = null;
    }
    // ------------------------------------------------------------------ bus
    /** The bus `to`: `role:<app>/<role>`, a node name, or `mac`. */
    wire(target) {
        if (target === "mac")
            return "mac";
        if ("role" in target)
            return `role:${this.app}/${target.role}`;
        return target.node;
    }
    /**
     * A request: `{reply}`'s value. `relay_down` / `timeout` / `busy` are retried with the **same
     * key** (minted when none is given), backoff 200 ms → 5 s, until `timeout` (default 30 s).
     */
    async request(target, topic, data, opts = {}) {
        const deadline = Date.now() + (opts.timeout === undefined ? DEFAULT_TIMEOUT_MS : ms(opts.timeout, "timeout"));
        const key = opts.key ?? this.newKey();
        const to = this.wire(target);
        let backoff = this.backoffMs[0]; // f47
        let last;
        for (;;) {
            const left = deadline - Date.now();
            if (left <= 0)
                throw last ?? new RpcError(ErrorCodes.Timeout, `${topic}: timed out`);
            try {
                const c = await this.client(deadline);
                const params = { to, topic, data: data ?? null, timeout_ms: Math.max(1, deadline - Date.now()), key };
                if (opts.durable)
                    params.durable = true;
                const r = await c.call("bus.request", params, { timeoutMs: Math.max(1, deadline - Date.now()) + 1_000 });
                return (r?.reply ?? null);
            }
            catch (e) {
                const err = asRpcError(e);
                if (!err.retryable || this.shut)
                    throw err;
                last = err;
                const wait = Math.min(backoff, deadline - Date.now());
                if (wait <= 0)
                    throw err;
                await delay(wait);
                backoff = Math.min(backoff * 2, this.backoffMs[1]); // f47
            }
        }
    }
    /** A signal to `target` (`null` = every instance that listens). → `{id, queued}`. */
    async signal(target, topic, data, opts = {}) {
        const params = { topic, data: data ?? null };
        if (target !== null)
            params.to = this.wire(target);
        if (opts.durable)
            params.durable = true;
        if (opts.ttl !== undefined)
            params.ttl_ms = ms(opts.ttl, "ttl");
        if (opts.key)
            params.key = opts.key;
        return this.call("bus.signal", params);
    }
    /** Answer requests matching `pattern` (must be within the role's `serve`). A throw → an error reply. */
    async serve(pattern, handler) {
        await this.register(this.serves, [pattern, handler], "bus.serve");
    }
    /** Receive signals matching `pattern` (must be within the role's `on`). */
    async on(pattern, handler) {
        await this.register(this.ons, [pattern, handler], "bus.on");
    }
    /**
     * Add a registration and send the whole list (the daemon keeps one list per connection). Added
     * after the connection is up, so a fresh connect does not send it twice; if that connection
     * drops, the reconnect re-sends it.
     */
    async register(list, entry, method) {
        const c = await this.client(Date.now() + DEFAULT_TIMEOUT_MS);
        list.push(entry);
        try {
            await c.call(method, { patterns: this.patterns(list) });
        }
        catch (e) {
            const err = asRpcError(e);
            if (err.kind === "relay_down" && !this.shut)
                return; // kept: the reconnect sends it
            const i = list.indexOf(entry);
            if (i >= 0)
                list.splice(i, 1);
            throw err;
        }
    }
    /**
     * Request `topic` from `target` every `every` (first after one interval, each with `timeout =
     * every`) until `stop()`. Failures are logged, never thrown; a `lease_lost` reply stops it and
     * calls `onLost` once (as the Rust `keep_alive_with`).
     */
    keepAlive(target, topic, data, every, onLost) {
        const period = ms(every, "every");
        if (period <= 0)
            throw new RpcError(ErrorCodes.InvalidParams, "every: must be > 0");
        let busy = false;
        let stopped = false;
        let beats = 0;
        let lost;
        const stop = () => {
            stopped = true;
            clearInterval(timer);
        };
        const timer = setInterval(() => {
            if (busy || stopped || this.stopping)
                return;
            busy = true;
            beats += 1;
            this.request(target, topic, data, { timeout: period })
                .catch((e) => {
                const err = asRpcError(e);
                if (err.reason === "lease_lost" && !stopped) {
                    lost = err;
                    stop();
                    onLost?.(err);
                    return;
                }
                return this.log("warn", `keepAlive ${topic}: ${err.message}`).catch(() => { });
            })
                .finally(() => {
                busy = false;
            });
        }, period);
        return {
            stop,
            get beats() {
                return beats;
            },
            get lost() {
                return lost;
            },
        };
    }
    /** A fresh idempotency key (ULID: 48-bit ms time + 80 random bits, Crockford base32). */
    newKey() {
        let t = Date.now();
        let s = "";
        for (let i = 0; i < 10; i++) {
            s = ULID[t % 32] + s;
            t = Math.floor(t / 32);
        }
        for (const b of randomBytes(16))
            s += ULID[b % 32];
        return s;
    }
    onNotification(c, method, params) {
        const p = (params ?? {});
        switch (method) {
            case "bus.request":
                void this.answer(c, String(p.id ?? p.msg?.id ?? ""), p.msg);
                return;
            case "bus.signal": {
                const msg = p.msg;
                for (const [pat, h] of this.ons) {
                    if (!topicMatches(pat, msg?.topic ?? ""))
                        continue;
                    Promise.resolve()
                        .then(() => h(msg))
                        .catch((e) => this.log("warn", `on ${msg.topic}: ${asRpcError(e).message}`).catch(() => { }));
                }
                return;
            }
            case "kv.changed": {
                const scope = (p.scope ?? "local");
                for (const w of this.watches) {
                    if (w.scope !== scope)
                        continue;
                    const key = typeof p.key === "string" ? p.key : undefined;
                    if (key !== undefined ? !key.startsWith(w.prefix) : p.prefix !== w.prefix)
                        continue;
                    try {
                        w.cb(p);
                    }
                    catch (e) {
                        process.stderr.write(`mmux-app-sdk: kv watch callback: ${String(e)}\n`);
                    }
                }
                return;
            }
            case "stream.incoming":
                void this.incoming(p);
                return;
            default:
                return;
        }
    }
    async answer(c, id, msg) {
        const h = this.serves.find(([pat]) => topicMatches(pat, msg?.topic ?? ""))?.[1];
        let params;
        if (!h) {
            params = { id, err: { code: "not_found", message: `no handler for ${msg?.topic}` } };
        }
        else {
            try {
                const r = await h(msg);
                params = { id, ok: r === undefined ? null : r };
            }
            catch (e) {
                const err = asRpcError(e);
                const out = { code: err.kind, message: err.message };
                if (err.reason)
                    out.reason = err.reason;
                params = { id, err: out };
            }
        }
        try {
            await c.call("bus.respond", params, { timeoutMs: 10_000 });
        }
        catch (e) {
            // the socket went away: the daemon already failed the request
            process.stderr.write(`mmux-app-sdk: bus.respond ${msg?.topic}: ${asRpcError(e).message}\n`);
        }
    }
    // ---------------------------------------------------------------- state
    /** This machine's KV (scope `local`). */
    get kv() {
        return new KvImpl(this, "local");
    }
    /** The app's fleet KV, on the role with `kv = true` (this role). Other roles: `fleetKvAt(role)`. */
    get fleetKv() {
        return new KvImpl(this, "fleet");
    }
    /** The app's fleet KV from another role: requests `mmux.kv.<op>` to `role:<app>/<role>`. */
    fleetKvAt(role) {
        return new KvImpl(this, "fleet", role);
    }
    /** @internal */
    addWatch(scope, prefix, cb) {
        const w = { scope, prefix, cb };
        this.watches.push(w);
        return () => {
            this.watches = this.watches.filter((x) => x !== w);
        };
    }
    /**
     * Queue `name`: on the socket when this role hosts it, else (`opts.role`) requests
     * `mmux.queue.<name>.<op>` to the hosting role.
     */
    queue(name, opts = {}) {
        return new QueueImpl(this, name, opts.role && opts.role !== this.role ? opts.role : undefined);
    }
    /** Queue `name` hosted by `role`, over the bus (`mmux.queue.<name>.<op>`); Rust `queue_at`. */
    queueAt(name, role) {
        return new QueueImpl(this, name, role);
    }
    /** An app's `[[exposes]]` port on the Mac (f25: request `mmux.expose.open` to `mac`). */
    get exposes() {
        return { open: (name) => this.request("mac", "mmux.expose.open", { name }) };
    }
    // ------------------------------------------------------ panes, agents, secrets, streams
    get panes() {
        return {
            spawn: (argv, o = {}) => this.call("pane.spawn", { argv, ...o }),
            write: async (pane, text) => {
                await this.call("pane.write", { pane: paneId(pane), text });
            },
            read: (pane) => this.call("pane.read", { pane: paneId(pane) }),
        };
    }
    get agents() {
        const wait = async (pane, states, o = {}) => {
            const deadline = o.timeout === undefined ? Infinity : Date.now() + ms(o.timeout, "timeout");
            for (;;) {
                const left = deadline - Date.now();
                if (left <= 0)
                    throw new RpcError(ErrorCodes.Timeout, `pane ${paneId(pane)}: no agent in ${states.join("|")}`, { code: "timeout" });
                const chunk = Math.max(1, Math.min(left, MAX_WAIT_MS));
                try {
                    const c = await this.client(Number.isFinite(deadline) ? deadline : undefined);
                    const r = await c.call("agents.wait", { pane: paneId(pane), states, timeout_ms: chunk }, { timeoutMs: chunk + 5_000 });
                    return r.agent;
                }
                catch (e) {
                    const err = asRpcError(e);
                    // a wait is a read: ask again after a timeout chunk or a daemon restart
                    if (err.kind !== "timeout" && err.kind !== "relay_down")
                        throw err;
                    if (deadline - Date.now() <= 0)
                        throw err;
                    if (err.kind === "relay_down")
                        await delay(BACKOFF_MS[0]);
                }
            }
        };
        return {
            list: async (pane) => (await this.call("agents.list", pane === undefined ? {} : { pane: paneId(pane) })).agents,
            wait,
            waitDone: async (pane, o = {}) => {
                const agent = await wait(pane, ["done"], o);
                return { agent, summary: agent.detail ?? "" };
            },
        };
    }
    get secrets() {
        return {
            get: async (name) => (await this.call("secret.get", { name })).value,
        };
    }
    get streams() {
        return {
            open: async (to, name) => {
                const r = await this.call("stream.open", { to: this.wire(to), name }, { timeout: DEFAULT_TIMEOUT_MS });
                return { id: r.stream, name, socket: await connectPath(r.path) };
            },
            accept: (name, cb) => {
                this.acceptors.set(name, cb);
                this.client().catch(() => { });
            },
        };
    }
    async incoming(p) {
        const cb = this.acceptors.get(String(p.name));
        if (!cb)
            return;
        try {
            const r = await this.call("stream.accept", { stream: p.stream });
            const socket = await connectPath(r.path ?? p.path);
            await cb({ id: String(p.stream), name: String(p.name), from: String(p.from ?? ""), role: String(p.role ?? ""), socket });
        }
        catch (e) {
            await this.log("warn", `stream ${p.name}: ${asRpcError(e).message}`).catch(() => { });
        }
    }
    // ------------------------------------------------------------- lifecycle
    /**
     * Run `fn` for ever. A throw is logged and the next run starts after 1 s. SIGTERM / SIGINT: the
     * current run may finish (≤ 5 s, sleeps wake early), then the process exits 0.
     */
    async loop(fn) {
        this.installSignals();
        this.looping = true;
        await this.waitReady();
        while (!this.stopping) {
            this.inIteration = true;
            try {
                await fn();
            }
            catch (e) {
                if (!this.stopping) {
                    const err = e instanceof Error ? e.message : String(e);
                    await this.log("error", `loop: ${err}`).catch(() => process.stderr.write(`mmux-app-sdk: loop: ${err}\n`));
                    await this.sleep(LOOP_PAUSE_MS);
                }
            }
            finally {
                this.inIteration = false;
            }
        }
        return this.finish();
    }
    /** For serve/on-only services: connect, then wait for SIGTERM / SIGINT and exit 0. */
    async run() {
        this.installSignals();
        this.looping = true;
        await this.waitReady();
        while (!this.stopping)
            await this.sleep(MAX_WAIT_MS);
        return this.finish();
    }
    /** Ask `loop` / `run` to stop as SIGTERM does. */
    stop() {
        if (this.stopping)
            return;
        this.stopping = true;
        this.wake();
        if (!this.looping)
            return; // no loop/run: the caller decides
        if (!this.inIteration) {
            // connecting, pausing or between runs: nothing to finish
            void this.finish();
            return;
        }
        setTimeout(() => void this.finish(), STOP_GRACE_MS).unref();
    }
    /** True once SIGTERM / `stop()` arrived. */
    get isStopping() {
        return this.stopping;
    }
    /** Sleep `d` (ms or `"10s"`); wakes early when the service is stopping. */
    sleep(d) {
        let t;
        try {
            t = ms(d, "sleep");
        }
        catch (e) {
            return Promise.reject(e);
        }
        if (this.stopping)
            return Promise.resolve();
        return new Promise((resolve) => {
            const done = () => {
                clearTimeout(timer);
                this.wakers.delete(done);
                resolve();
            };
            const timer = setTimeout(done, t);
            this.wakers.add(done);
        });
    }
    /** Into the instance log ring (`mmux apps logs`). */
    async log(level, msg) {
        await this.call("log", { level, msg }, { timeout: 5_000 });
    }
    /** For `health = "push"`: call at least every 30 s. */
    async healthOk() {
        await this.call("health.ok", {});
    }
    async waitReady() {
        while (!this.stopping) {
            try {
                await this.client();
                return;
            }
            catch (e) {
                const err = asRpcError(e);
                if (err.kind === "invalid_params" || this.shut)
                    throw err;
            }
        }
    }
    wake() {
        for (const w of [...this.wakers])
            w();
    }
    finished = false;
    finish() {
        if (!this.finished) {
            this.finished = true;
            this.close();
            this.exitFn(0);
        }
        // with an `exit` hook (tests) the process keeps running: park
        return new Promise(() => { });
    }
    installSignals() {
        if (this.signalsInstalled)
            return;
        this.signalsInstalled = true;
        const h = () => this.stop();
        process.on("SIGTERM", h);
        process.on("SIGINT", h);
    }
}
function connectPath(path) {
    return new Promise((resolve, reject) => {
        const s = net.createConnection(path);
        s.once("connect", () => {
            s.removeListener("error", reject);
            resolve(s);
        });
        s.once("error", (e) => reject(asRpcError(e)));
    });
}
class KvImpl {
    app;
    scope;
    role;
    constructor(app, scope, role) {
        this.app = app;
        this.scope = scope;
        this.role = role;
    }
    op(op, params) {
        if (this.role)
            return this.app.request({ role: this.role }, `mmux.kv.${op}`, params);
        return this.app.call(`kv.${op}`, { ...params, scope: this.scope });
    }
    get(key) {
        return this.op("get", { key });
    }
    async put(key, value, opts = {}) {
        const p = { key, value };
        if (opts.ifRev !== undefined)
            p.if_rev = opts.ifRev;
        return (await this.op("put", p)).rev;
    }
    async del(key, opts = {}) {
        const p = { key };
        if (opts.ifRev !== undefined)
            p.if_rev = opts.ifRev;
        return Boolean((await this.op("del", p))?.deleted);
    }
    list(prefix = "", opts = {}) {
        const p = { prefix };
        if (opts.after !== undefined)
            p.after = opts.after;
        if (opts.limit !== undefined)
            p.limit = opts.limit;
        return this.op("list", p);
    }
    async watch(prefix, cb) {
        if (this.role)
            throw new RpcError(ErrorCodes.InvalidParams, "watch: only on the hosting role's socket", { code: "invalid_params" });
        await this.app.ready();
        const off = this.app.addWatch(this.scope, prefix, cb);
        try {
            await this.app.call("kv.watch", { prefix, scope: this.scope });
        }
        catch (e) {
            const err = asRpcError(e);
            if (err.kind !== "relay_down") {
                off();
                throw err;
            }
        }
        return off;
    }
}
class QueueImpl {
    app;
    name;
    role;
    constructor(app, name, role) {
        this.app = app;
        this.name = name;
        this.role = role;
    }
    op(op, params) {
        if (this.role)
            return this.app.request({ role: this.role }, `mmux.queue.${this.name}.${op}`, params);
        return this.app.call(`queue.${op}`, { ...params, queue: this.name });
    }
    async put(data, opts = {}) {
        const p = { data: data ?? null };
        if (opts.key)
            p.key = opts.key;
        if (opts.id)
            p.id = opts.id;
        if (opts.priority !== undefined)
            p.priority = opts.priority;
        if (opts.notBeforeMs !== undefined)
            p.not_before_ms = opts.notBeforeMs;
        return (await this.op("put", p)).id;
    }
    claim(opts = {}) {
        const p = {};
        if (opts.max !== undefined)
            p.max = opts.max;
        if (opts.lease !== undefined)
            p.lease_ms = ms(opts.lease, "lease");
        if (opts.worker)
            p.worker = opts.worker;
        return this.op("claim", p);
    }
    async heartbeat(lease, leaseFor) {
        const p = { lease };
        if (leaseFor !== undefined)
            p.lease_ms = ms(leaseFor, "lease");
        return (await this.op("heartbeat", p)).expires_ms;
    }
    async ack(lease, result) {
        const p = { lease };
        if (result !== undefined)
            p.result = result;
        await this.op("ack", p);
    }
    async nack(lease, opts = {}) {
        const p = { lease };
        if (opts.retryIn !== undefined)
            p.retry_in_ms = ms(opts.retryIn, "retryIn");
        await this.op("nack", p);
    }
    list(opts = {}) {
        const p = {};
        if (opts.state)
            p.state = opts.state;
        if (opts.limit !== undefined)
            p.limit = opts.limit;
        return this.op("list", p);
    }
    stats() {
        return this.op("stats", {});
    }
}
