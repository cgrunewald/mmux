// Every SDK command on any machine (CONTRACTS §18; bead f55). The same surface as the Rust SDK's
// `mmux_app_sdk::remote`. Importing this module adds `app.machine(node)` / `app.machines(selector)`
// to `App` (index.js stays self-contained for vendoring; this file only imports it):
//
//   import { App } from "@mmux/app-sdk"; import "@mmux/app-sdk/dist/remote.js";
//
//   app.machine("omarchy").panes.spawn(argv)   this node? the method itself
//                                              else remote.call{node, method, params, timeout_ms}
//                                              (the daemon sends mmux.call; omarchy authorizes)
//   await app.machines("*").agents.list()      remote.nodes{selector} (verified roster/placement),
//                                              every node in parallel, per-node timeout
//                                              → [{node, ok, value | error}], no node dropped
//
// Typed errors (all `RpcError`s): GrantMissingOnTarget (the grant is missing ON that node),
// Unreachable (link/hub down, or no answer within the per-node timeout), OldDaemon (no remote
// calls there).
import * as net from "node:net";
import * as readline from "node:readline";
import { App, ErrorCodes, parseDuration, RpcError } from "./index.js";
/** `data.reason`s of remote calls (§18.3). */
export const RemoteReasons = {
    GrantMissingOnTarget: "grant_missing_on_target",
    Unreachable: "unreachable",
    OldDaemon: "old_daemon",
    UnknownMethod: "unknown_method",
    LocalOnly: "local_only",
};
/** Per-node timeout when none is given. */
export const DEFAULT_NODE_TIMEOUT_MS = 30_000;
/** Extra time the socket call gets over the remote call's own timeout. */
const SLACK_MS = 2_000;
/** A failed call on another node: an `RpcError` (`code`, `kind`, `reason`) with the `node`. */
export class RemoteError extends RpcError {
    node;
    constructor(node, code, message, data) {
        super(code, message, data);
        this.node = node;
        this.name = new.target.name;
    }
}
/** The app lacks the method's grant on that node (checked there). */
export class GrantMissingOnTarget extends RemoteError {
}
/** That node could not be reached, or did not answer within the per-node timeout. */
export class Unreachable extends RemoteError {
}
/** That node's mmuxd has no remote calls (§14). */
export class OldDaemon extends RemoteError {
}
/** Type an error from a call on `node`. */
export function remoteError(node, e) {
    if (e instanceof RemoteError)
        return e;
    if (!(e instanceof RpcError))
        return e instanceof Error ? e : new Error(String(e));
    const data = e.data ?? { code: e.kind };
    switch (e.reason) {
        case RemoteReasons.GrantMissingOnTarget:
            return new GrantMissingOnTarget(node, e.code, e.message, data);
        case RemoteReasons.Unreachable:
            return new Unreachable(node, e.code, e.message, data);
        case RemoteReasons.OldDaemon:
            return new OldDaemon(node, e.code, e.message, data);
        default:
            return e;
    }
}
function unreachable(node, ms) {
    return new Unreachable(node, ErrorCodes.Timeout, `${node}: no answer within ${ms} ms`, { code: "timeout", reason: RemoteReasons.Unreachable });
}
function toMs(d) {
    const v = parseDuration(d);
    if (v === undefined)
        throw new RpcError(ErrorCodes.InvalidParams, `bad duration ${String(d)}`, { code: "invalid_params" });
    return v;
}
/** `p` or `Unreachable` after `ms`. */
function within(p, node, ms) {
    let timer;
    const t = new Promise((_, reject) => {
        timer = setTimeout(() => reject(unreachable(node, ms)), ms);
    });
    return Promise.race([p, t]).finally(() => clearTimeout(timer));
}
function paneId(p) {
    return typeof p === "string" ? p : p.pane;
}
function followOf(node, socket) {
    const rl = readline.createInterface({ input: socket, crlfDelay: Infinity });
    return {
        node,
        close: () => {
            rl.close();
            socket.destroy();
        },
        async *[Symbol.asyncIterator]() {
            try {
                for await (const line of rl) {
                    if (line.trim())
                        yield JSON.parse(line);
                }
            }
            finally {
                socket.destroy();
            }
        },
    };
}
function connect(node, path) {
    return new Promise((resolve, reject) => {
        const s = net.createConnection(path);
        s.once("connect", () => {
            s.removeAllListeners("error");
            s.on("error", () => { });
            resolve(s);
        });
        s.once("error", (e) => reject(new Unreachable(node, ErrorCodes.RelayDown, `stream socket ${path}: ${e.message}`, { code: "relay_down", reason: RemoteReasons.Unreachable })));
    });
}
/** The service API bound to one node (`app.machine(node)`). */
export class Machine {
    app;
    node;
    timeoutMs;
    constructor(app, node, timeoutMs = DEFAULT_NODE_TIMEOUT_MS) {
        this.app = app;
        this.node = node;
        this.timeoutMs = timeoutMs;
    }
    /** This app's own node: calls go straight to the local method. */
    get isLocal() {
        return this.node === this.app.node;
    }
    /** The longest one call on this node may take. */
    withTimeout(t) {
        return new Machine(this.app, this.node, toMs(t));
    }
    /** Any app-socket method on this node. */
    async call(method, params = {}) {
        try {
            if (this.isLocal)
                return await this.app.call(method, params, { timeout: this.timeoutMs });
            const p = { node: this.node, method, params, timeout_ms: this.timeoutMs };
            return await within(this.app.call("remote.call", p, { timeout: this.timeoutMs + SLACK_MS }), this.node, this.timeoutMs + SLACK_MS);
        }
        catch (e) {
            if (!this.isLocal && e instanceof RpcError && !(e instanceof RemoteError) && e.kind === "timeout" && e.message.startsWith("remote.call:")) {
                throw unreachable(this.node, this.timeoutMs); // the socket call's own deadline
            }
            throw remoteError(this.node, e);
        }
    }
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
            const t = o.timeout === undefined ? this.timeoutMs : toMs(o.timeout);
            const m = new Machine(this.app, this.node, Math.max(this.timeoutMs, t + SLACK_MS));
            return (await m.call("agents.wait", { pane: paneId(pane), states, timeout_ms: t })).agent;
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
    /** This app's instances there: `{node, instances}`. */
    status() {
        return this.call("app.status", {});
    }
    /** The log ring of this app's `role` there. */
    logs(role, opts = {}) {
        return this.call("app.logs", { role, since_seq: opts.sinceSeq ?? 0 });
    }
    /** Follow `role`'s log there, in order, until the instance stops or `close()`. */
    async follow(role, opts = {}) {
        const r = await this.call("app.logs", { role, since_seq: opts.sinceSeq ?? 0, follow: true });
        return followOf(this.node, await connect(this.node, r.path));
    }
}
/** A fan-out (`app.machines(selector)`): each call runs on every node in parallel. */
export class Machines {
    app;
    selector;
    timeoutMs;
    constructor(app, selector = "*", opts = {}) {
        this.app = app;
        this.selector = selector;
        this.timeoutMs = opts.timeout === undefined ? DEFAULT_NODE_TIMEOUT_MS : toMs(opts.timeout);
    }
    /** The nodes the selector resolves to now (the daemon's verified roster / placement). */
    async nodes() {
        return (await this.app.call("remote.nodes", { selector: this.selector })).nodes;
    }
    /** Run `fn` on every node; each bounded by the per-node timeout; one result per node, in order. */
    async each(fn) {
        const nodes = await this.nodes();
        return Promise.all(nodes.map(async (node) => {
            try {
                const value = await within(fn(new Machine(this.app, node, this.timeoutMs)), node, this.timeoutMs + SLACK_MS);
                return { node, ok: true, value };
            }
            catch (e) {
                return { node, ok: false, error: remoteError(node, e) };
            }
        }));
    }
    call(method, params = {}) {
        return this.each((m) => m.call(method, params));
    }
    get panes() {
        return { spawn: (argv, o = {}) => this.each((m) => m.panes.spawn(argv, o)) };
    }
    get agents() {
        return { list: (pane) => this.each((m) => m.agents.list(pane)) };
    }
    status() {
        return this.each((m) => m.status());
    }
    logs(role, opts = {}) {
        return this.each((m) => m.logs(role, opts));
    }
}
App.prototype.machine = function (node, opts = {}) {
    return new Machine(this, node, opts.timeout === undefined ? DEFAULT_NODE_TIMEOUT_MS : toMs(opts.timeout));
};
App.prototype.machines = function (selector = "*", opts = {}) {
    return new Machines(this, selector, opts);
};
