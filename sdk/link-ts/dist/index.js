// @mmux/link-sdk: write a custom mmux link driver in TypeScript (harness/apps/CONTRACTS.md §5.4).
// mmuxd starts the driver (sha256-pinned, with consent) and speaks newline-delimited JSON on its
// stdin/stdout; stderr goes to the daemon log. The driver only moves frames: resume, signatures,
// rules and dedupe stay in the daemon's session layer. MIT. No runtime dependencies.
//
//   bus ─ hello ──────────► driver ─ ready{name, caps, listen?}   (start() may bind first)
//   bus ─ dial{conn,url} ─► spec.dial(target, conn) → {send, close}; conn.open() | conn.closed(r)
//   bus ─ frame{conn,b64} ► handler.send(bytes)        driver ─ conn.frame(bytes) ─► frame{conn,b64}
//   bus ─ close{conn} ────► handler.close()            driver ─ conn.closed(r) ───► closed{conn,reason}
//   bus ─ listen{url} ────► spec.listen(url, accept); accept(remote, handler) ─► accept{conn ≥ 2^32}
//   a bad line / bad base64 / oversized frame for a conn ─► that conn is closed
//
//   import { driver } from "@mmux/link-sdk";
//   driver({ name: "tcp", dial(target, conn) {
//     const s = net.connect(...); s.on("connect", () => conn.open()); s.on("data", (b) => conn.frame(b));
//     s.on("close", () => conn.closed("eof"));
//     return { send: (b) => s.write(b), close: () => s.end() };
//   } });
/** Protocol version sent in `hello`. */
export const PROTO = 1;
/** Max line (bytes) and conns per driver (§5.4.1); max decoded frame = `MAX_LINK_FRAME`. */
export const MAX_LINE = 2 * 1024 * 1024;
export const MAX_CONNS = 64;
export const MAX_FRAME = 1 << 20;
/** Driver-chosen (accepted) conn ids start here so they never collide with the bus's dial ids. */
export const ACCEPT_ID_BASE = 2 ** 32;
/** Every op name (§5.4 table order). */
export const OPS = ["hello", "ready", "dial", "listen", "open", "accept", "frame", "close", "closed", "log"];
const B64 = /^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/;
function errText(e) {
    return e instanceof Error ? e.message : String(e);
}
/** Run a driver on stdin/stdout (or `opts.input` / `opts.output`). */
export function driver(spec, opts = {}) {
    const input = opts.input ?? process.stdin;
    const output = opts.output ?? process.stdout;
    const realStdio = opts.output === undefined;
    const exitOnEnd = opts.exitOnEnd ?? opts.input === undefined;
    if (realStdio) {
        // stdout carries the protocol: stray console output goes to stderr
        const toErr = (...a) => process.stderr.write(a.map((x) => (typeof x === "string" ? x : JSON.stringify(x))).join(" ") + "\n");
        console.log = toErr;
        console.info = toErr;
        console.debug = toErr;
    }
    const send = (m) => {
        output.write(JSON.stringify(m) + "\n");
    };
    const log = (level, msg) => send({ op: "log", level, msg });
    const conns = new Map();
    let nextAccept = ACCEPT_ID_BASE;
    let listening = false;
    class ConnImpl {
        id;
        done = false;
        opened;
        constructor(id, opened) {
            this.id = id;
            this.opened = opened;
        }
        get isClosed() {
            return this.done;
        }
        open() {
            if (this.done || this.opened)
                return;
            this.opened = true;
            send({ op: "open", conn: this.id });
        }
        frame(bytes) {
            if (this.done)
                return;
            if (bytes.length > MAX_FRAME) {
                drop(this.id, `frame too large (${bytes.length} > ${MAX_FRAME})`);
                return;
            }
            send({ op: "frame", conn: this.id, b64: Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString("base64") });
        }
        closed(reason) {
            if (this.done)
                return;
            this.done = true;
            conns.delete(this.id);
            send({ op: "closed", conn: this.id, reason });
        }
        /** The bus closed it: no `closed` back. */
        gone() {
            this.done = true;
            conns.delete(this.id);
        }
    }
    /** Close a conn for a protocol error: the handler stops, the daemon hears `closed`. */
    const drop = (id, reason) => {
        const e = conns.get(id);
        if (!e)
            return;
        e.conn.closed(reason);
        try {
            e.handler?.close();
        }
        catch (err) {
            log("warn", `conn ${id}: close: ${errText(err)}`);
        }
    };
    const accept = (remote, handler) => {
        const id = nextAccept++;
        const conn = new ConnImpl(id, true);
        if (conns.size >= MAX_CONNS) {
            queueMicrotask(() => handler.close());
            conn.gone();
            log("warn", `refused an inbound conn from ${remote}: ${MAX_CONNS} conns`);
            return conn;
        }
        conns.set(id, { conn, handler });
        send({ op: "accept", conn: id, remote });
        return conn;
    };
    const handle = async (m) => {
        switch (m.op) {
            case "hello": {
                let bound = undefined;
                if (spec.start)
                    bound = await spec.start();
                const ready = { op: "ready", name: spec.name, caps: spec.listen ? ["dial", "listen"] : ["dial"] };
                if (typeof bound === "string" && bound)
                    ready.listen = bound;
                send(ready);
                return;
            }
            case "dial": {
                const id = Number(m.conn);
                if (!Number.isSafeInteger(id) || conns.has(id)) {
                    log("warn", `dial: bad or busy conn id ${m.conn}`);
                    return;
                }
                if (conns.size >= MAX_CONNS) {
                    send({ op: "closed", conn: id, reason: `too many conns (${MAX_CONNS})` });
                    return;
                }
                const conn = new ConnImpl(id, false);
                const entry = { conn };
                conns.set(id, entry);
                const target = { url: String(m.url ?? ""), peer: String(m.peer ?? "") };
                if (typeof m.token === "string")
                    target.token = m.token;
                if (typeof m.proxy === "string")
                    target.proxy = m.proxy;
                try {
                    const h = await spec.dial(target, conn);
                    if (conn.isClosed) {
                        h?.close();
                        return;
                    }
                    entry.handler = h;
                    for (const b of entry.early ?? [])
                        h.send(b);
                    entry.early = undefined;
                }
                catch (e) {
                    conn.closed(errText(e));
                }
                return;
            }
            case "listen":
                if (!spec.listen) {
                    log("warn", "listen: this driver has no listen mode");
                    return;
                }
                if (listening)
                    return;
                listening = true;
                await spec.listen(String(m.url ?? ""), accept);
                return;
            case "frame": {
                const e = conns.get(Number(m.conn));
                if (!e)
                    return; // late frame for a closed conn
                const b64 = typeof m.b64 === "string" ? m.b64 : "";
                if (!B64.test(b64))
                    return drop(e.conn.id, "bad b64 from bus");
                const bytes = Buffer.from(b64, "base64");
                if (bytes.length > MAX_FRAME)
                    return drop(e.conn.id, `frame too large (${bytes.length} > ${MAX_FRAME})`);
                const view = new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength);
                if (!e.handler) {
                    (e.early ??= []).push(view);
                    if (e.early.length > 64)
                        drop(e.conn.id, "frames before dial returned");
                    return;
                }
                try {
                    e.handler.send(view);
                }
                catch (err) {
                    drop(e.conn.id, `send: ${errText(err)}`);
                }
                return;
            }
            case "close": {
                const e = conns.get(Number(m.conn));
                if (!e)
                    return;
                e.conn.gone();
                try {
                    e.handler?.close();
                }
                catch (err) {
                    log("warn", `conn ${e.conn.id}: close: ${errText(err)}`);
                }
                return;
            }
            default:
                log("debug", `unknown op ${JSON.stringify(m.op)}`);
        }
    };
    /** A line that is not a valid op: close the conn it names, if it names one. */
    const badLine = (head, why) => {
        const m = /"conn"\s*:\s*(\d+)/.exec(head);
        const id = m ? Number(m[1]) : NaN;
        if (conns.has(id))
            drop(id, `bad line from bus: ${why}`);
        else
            log("warn", `bad line from bus: ${why}`);
    };
    const onLine = (line) => {
        if (!line.trim())
            return;
        let m;
        try {
            m = JSON.parse(line);
        }
        catch (e) {
            return badLine(line.slice(0, 256), errText(e));
        }
        if (!m || typeof m !== "object" || typeof m.op !== "string")
            return badLine(line.slice(0, 256), "no op");
        handle(m).catch((e) => log("error", errText(e)));
    };
    // newline splitter with the §5.4 line limit
    let buf = "";
    let skipping = false; // inside an over-long line: drop until its newline
    let skipHead = "";
    const done = new Promise((resolve) => {
        input.setEncoding?.("utf8");
        input.on("data", (chunk) => {
            buf += typeof chunk === "string" ? chunk : chunk.toString("utf8");
            for (;;) {
                const nl = buf.indexOf("\n");
                if (nl < 0)
                    break;
                const line = buf.slice(0, nl);
                buf = buf.slice(nl + 1);
                if (skipping) {
                    skipping = false;
                    badLine(skipHead, "line too long");
                    continue;
                }
                if (Buffer.byteLength(line) > MAX_LINE) {
                    badLine(line.slice(0, 256), "line too long");
                    continue;
                }
                onLine(line.replace(/\r$/, ""));
            }
            if (!skipping && Buffer.byteLength(buf) > MAX_LINE) {
                skipping = true;
                skipHead = buf.slice(0, 256);
                buf = "";
            }
            else if (skipping) {
                buf = "";
            }
        });
        input.on("end", () => {
            for (const [id, e] of [...conns]) {
                e.conn.gone();
                try {
                    e.handler?.close();
                }
                catch (err) {
                    process.stderr.write(`link-sdk: conn ${id}: close: ${errText(err)}\n`);
                }
            }
            resolve();
            if (exitOnEnd)
                process.exit(0);
        });
    });
    return { log, done, conns: () => [...conns.keys()] };
}
