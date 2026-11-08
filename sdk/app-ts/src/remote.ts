// Every SDK command on any machine (CONTRACTS §18; bead f55). The same surface as the Rust SDK's
// `mmux_app_sdk::remote`. f51: part of the single-file SDK (scripts/bundle.mjs inlines it into
// dist/index.js, which scaffolded and vendored apps ship); `app.machine(node)` / `app.machines(selector)`
// are App methods:
//
//   import { App } from "@mmux/app-sdk";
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
import type { AgentInfo, Pane } from "./index.js";
import type { Duration } from "./core.js";
import type { App } from "./index.js"; // f51: types only from index (no ESM cycle)
import { ErrorCodes, parseDuration, RpcError } from "./core.js"; // f51
import { AgentsApi } from "./agents.js"; // f51
import type { AgentSessionRecord, AgentsPort, SessionFilter } from "./agents.js"; // f51
import { CommandsApi } from "./commands.js"; // f63

/** Which nodes `machines` fans out to. */
export type Selector = "*" | { label: string } | { nodes: string[] } | { role: string };

/** `data.reason`s of remote calls (§18.3). */
export const RemoteReasons = {
  GrantMissingOnTarget: "grant_missing_on_target",
  Unreachable: "unreachable",
  OldDaemon: "old_daemon",
  UnknownMethod: "unknown_method",
  LocalOnly: "local_only",
} as const;

/** Per-node timeout when none is given. */
export const DEFAULT_NODE_TIMEOUT_MS = 30_000;
/** Extra time the socket call gets over the remote call's own timeout. */
const SLACK_MS = 2_000;

/** A failed call on another node: an `RpcError` (`code`, `kind`, `reason`) with the `node`. */
export class RemoteError extends RpcError {
  constructor(
    readonly node: string,
    code: number,
    message: string,
    data?: unknown,
  ) {
    super(code, message, data);
    this.name = new.target.name;
  }
}

/** The app lacks the method's grant on that node (checked there). */
export class GrantMissingOnTarget extends RemoteError {}
/** That node could not be reached, or did not answer within the per-node timeout. */
export class Unreachable extends RemoteError {}
/** That node's mmuxd has no remote calls (§14). */
export class OldDaemon extends RemoteError {}

/** Type an error from a call on `node`. */
export function remoteError(node: string, e: unknown): Error {
  if (e instanceof RemoteError) return e;
  if (!(e instanceof RpcError)) return e instanceof Error ? e : new Error(String(e));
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

function unreachable(node: string, ms: number): Unreachable {
  return new Unreachable(node, ErrorCodes.Timeout, `${node}: no answer within ${ms} ms`, { code: "timeout", reason: RemoteReasons.Unreachable });
}

function toMs(d: Duration): number {
  const v = parseDuration(d);
  if (v === undefined) throw new RpcError(ErrorCodes.InvalidParams, `bad duration ${String(d)}`, { code: "invalid_params" });
  return v;
}

/** `p` or `Unreachable` after `ms`. */
function within<T>(p: Promise<T>, node: string, ms: number): Promise<T> {
  let timer: NodeJS.Timeout | undefined;
  const t = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(unreachable(node, ms)), ms);
  });
  return Promise.race([p, t]).finally(() => clearTimeout(timer));
}

function paneOf(p: Pane | string): string { // f51: renamed (one scope in the bundled dist/index.js)
  return typeof p === "string" ? p : p.pane;
}

/** One `app.logs` line. */
export interface LogLine {
  seq: number;
  t_ms: number;
  stream: "out" | "err" | "sup";
  text: string;
}

/** A followed log: `for await (const line of follow)`; ends when the instance stops or `close()`. */
export interface LogFollow extends AsyncIterable<LogLine> {
  readonly node: string;
  close(): void;
}

function followOf(node: string, socket: net.Socket): LogFollow {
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
          if (line.trim()) yield JSON.parse(line) as LogLine;
        }
      } finally {
        socket.destroy();
      }
    },
  };
}

function connect(node: string, path: string): Promise<net.Socket> {
  return new Promise((resolve, reject) => {
    const s = net.createConnection(path);
    s.once("connect", () => {
      s.removeAllListeners("error");
      s.on("error", () => {});
      resolve(s);
    });
    s.once("error", (e) => reject(new Unreachable(node, ErrorCodes.RelayDown, `stream socket ${path}: ${e.message}`, { code: "relay_down", reason: RemoteReasons.Unreachable })));
  });
}

/** The service API bound to one node (`app.machine(node)`). */
export class Machine {
  constructor(
    readonly app: App,
    readonly node: string,
    readonly timeoutMs: number = DEFAULT_NODE_TIMEOUT_MS,
  ) {}

  /** This app's own node: calls go straight to the local method. */
  get isLocal(): boolean {
    return this.node === this.app.node;
  }

  /** The longest one call on this node may take. */
  withTimeout(t: Duration): Machine {
    return new Machine(this.app, this.node, toMs(t));
  }

  /** Any app-socket method on this node. */
  async call<R = any>(method: string, params: unknown = {}): Promise<R> {
    try {
      if (this.isLocal) return await this.app.call<R>(method, params, { timeout: this.timeoutMs });
      const p = { node: this.node, method, params, timeout_ms: this.timeoutMs };
      return await within(this.app.call<R>("remote.call", p, { timeout: this.timeoutMs + SLACK_MS }), this.node, this.timeoutMs + SLACK_MS);
    } catch (e) {
      if (!this.isLocal && e instanceof RpcError && !(e instanceof RemoteError) && e.kind === "timeout" && e.message.startsWith("remote.call:")) {
        throw unreachable(this.node, this.timeoutMs); // the socket call's own deadline
      }
      throw remoteError(this.node, e);
    }
  }

  get panes(): {
    spawn(argv: string[], opts?: { cwd?: string; env?: Record<string, string>; session?: string }): Promise<Pane>;
    write(pane: Pane | string, text: string): Promise<void>;
    read(pane: Pane | string): Promise<{ pane: string; text: string; seq: number; cols: number; rows: number; truncated: boolean }>;
  } {
    return {
      spawn: (argv, o = {}) => this.call<Pane>("pane.spawn", { argv, ...o }),
      write: async (pane, text) => {
        await this.call("pane.write", { pane: paneOf(pane), text });
      },
      read: (pane) => this.call("pane.read", { pane: paneOf(pane) }),
    };
  }

  /** Agent sessions on this node (§17, f51) and the older per-pane calls. */
  get agents(): AgentsApi {
    const wait = async (pane: Pane | string, states: Array<AgentInfo["state"]>, o: { timeout?: Duration } = {}) => {
      const t = o.timeout === undefined ? this.timeoutMs : toMs(o.timeout);
      const m = new Machine(this.app, this.node, Math.max(this.timeoutMs, t + SLACK_MS));
      return (await m.call<{ agent: AgentInfo }>("agents.wait", { pane: paneOf(pane), states, timeout_ms: t })).agent;
    };
    const port: AgentsPort = { app: this.app, node: this.node, call: (m, p, t) => (t === undefined ? this : this.withTimeout(t)).call(m, p) }; // f51
    return new AgentsApi(port, { // f51
      list: async (pane) => (await this.call<{ agents: AgentInfo[] }>("agents.list", pane === undefined ? {} : { pane: paneOf(pane) })).agents,
      wait,
      waitDone: async (pane, o = {}) => {
        const agent = await wait(pane, ["done"], o);
        return { agent, summary: agent.detail ?? "" };
      },
    }); // f51
  }

  /** Commands in the mmux app on this node (§19.3; grant ui.commands there). */ // f63
  get commands(): CommandsApi { // f63
    return new CommandsApi(this); // f63
  } // f63

  /** This app's instances there: `{node, instances}`. */
  status(): Promise<{ node: string; instances: Array<Record<string, unknown>> }> {
    return this.call("app.status", {});
  }

  /** The log ring of this app's `role` there. */
  logs(role: string, opts: { sinceSeq?: number } = {}): Promise<{ lines: LogLine[]; next_seq: number; truncated: boolean }> {
    return this.call("app.logs", { role, since_seq: opts.sinceSeq ?? 0 });
  }

  /** Follow `role`'s log there, in order, until the instance stops or `close()`. */
  async follow(role: string, opts: { sinceSeq?: number } = {}): Promise<LogFollow> {
    const r = await this.call<{ path: string }>("app.logs", { role, since_seq: opts.sinceSeq ?? 0, follow: true });
    return followOf(this.node, await connect(this.node, r.path));
  }
}

/** One node's answer in a fan-out. */
export interface NodeResult<T = any> {
  node: string;
  ok: boolean;
  value?: T;
  error?: Error;
}

/** A fan-out (`app.machines(selector)`): each call runs on every node in parallel. */
export class Machines {
  readonly timeoutMs: number;

  constructor(
    readonly app: App,
    readonly selector: Selector = "*",
    opts: { timeout?: Duration } = {},
  ) {
    this.timeoutMs = opts.timeout === undefined ? DEFAULT_NODE_TIMEOUT_MS : toMs(opts.timeout);
  }

  /** The nodes the selector resolves to now (the daemon's verified roster / placement). */
  async nodes(): Promise<string[]> {
    return (await this.app.call<{ nodes: string[] }>("remote.nodes", { selector: this.selector })).nodes;
  }

  /** Run `fn` on every node; each bounded by the per-node timeout; one result per node, in order. */
  async each<T>(fn: (m: Machine) => Promise<T>): Promise<NodeResult<T>[]> {
    const nodes = await this.nodes();
    return Promise.all(
      nodes.map(async (node): Promise<NodeResult<T>> => {
        try {
          const value = await within(fn(new Machine(this.app, node, this.timeoutMs)), node, this.timeoutMs + SLACK_MS);
          return { node, ok: true, value };
        } catch (e) {
          return { node, ok: false, error: remoteError(node, e) };
        }
      }),
    );
  }

  call<R = any>(method: string, params: unknown = {}): Promise<NodeResult<R>[]> {
    return this.each((m) => m.call<R>(method, params));
  }

  get panes(): { spawn(argv: string[], opts?: { cwd?: string; env?: Record<string, string>; session?: string }): Promise<NodeResult<Pane>[]> } {
    return { spawn: (argv, o = {}) => this.each((m) => m.panes.spawn(argv, o)) };
  }

  get agents(): { list(pane?: Pane | string): Promise<NodeResult<AgentInfo[]>[]>; sessions: { list(filter?: SessionFilter): Promise<NodeResult<AgentSessionRecord[]>[]> } } {
    return {
      list: (pane) => this.each((m) => m.agents.list(pane)),
      sessions: { list: (filter) => this.each((m) => m.agents.sessions.list(filter)) }, // f51
    };
  }

  status(): Promise<NodeResult<{ node: string; instances: Array<Record<string, unknown>> }>[]> {
    return this.each((m) => m.status());
  }

  logs(role: string, opts: { sinceSeq?: number } = {}): Promise<NodeResult<{ lines: LogLine[]; next_seq: number; truncated: boolean }>[]> {
    return this.each((m) => m.logs(role, opts));
  }
}
// f51: machine() / machines() are App methods in index.ts (no module augmentation: one bundled file).
