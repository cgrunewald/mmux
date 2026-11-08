import type { AgentInfo, Duration, Pane } from "./index.js";
import { App, RpcError } from "./index.js";
/** Which nodes `machines` fans out to. */
export type Selector = "*" | {
    label: string;
} | {
    nodes: string[];
} | {
    role: string;
};
/** `data.reason`s of remote calls (§18.3). */
export declare const RemoteReasons: {
    readonly GrantMissingOnTarget: "grant_missing_on_target";
    readonly Unreachable: "unreachable";
    readonly OldDaemon: "old_daemon";
    readonly UnknownMethod: "unknown_method";
    readonly LocalOnly: "local_only";
};
/** Per-node timeout when none is given. */
export declare const DEFAULT_NODE_TIMEOUT_MS = 30000;
/** A failed call on another node: an `RpcError` (`code`, `kind`, `reason`) with the `node`. */
export declare class RemoteError extends RpcError {
    readonly node: string;
    constructor(node: string, code: number, message: string, data?: unknown);
}
/** The app lacks the method's grant on that node (checked there). */
export declare class GrantMissingOnTarget extends RemoteError {
}
/** That node could not be reached, or did not answer within the per-node timeout. */
export declare class Unreachable extends RemoteError {
}
/** That node's mmuxd has no remote calls (§14). */
export declare class OldDaemon extends RemoteError {
}
/** Type an error from a call on `node`. */
export declare function remoteError(node: string, e: unknown): Error;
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
/** The service API bound to one node (`app.machine(node)`). */
export declare class Machine {
    readonly app: App;
    readonly node: string;
    readonly timeoutMs: number;
    constructor(app: App, node: string, timeoutMs?: number);
    /** This app's own node: calls go straight to the local method. */
    get isLocal(): boolean;
    /** The longest one call on this node may take. */
    withTimeout(t: Duration): Machine;
    /** Any app-socket method on this node. */
    call<R = any>(method: string, params?: unknown): Promise<R>;
    get panes(): {
        spawn(argv: string[], opts?: {
            cwd?: string;
            env?: Record<string, string>;
            session?: string;
        }): Promise<Pane>;
        write(pane: Pane | string, text: string): Promise<void>;
        read(pane: Pane | string): Promise<{
            pane: string;
            text: string;
            seq: number;
            cols: number;
            rows: number;
            truncated: boolean;
        }>;
    };
    get agents(): {
        list(pane?: Pane | string): Promise<AgentInfo[]>;
        wait(pane: Pane | string, states: Array<AgentInfo["state"]>, opts?: {
            timeout?: Duration;
        }): Promise<AgentInfo>;
        waitDone(pane: Pane | string, opts?: {
            timeout?: Duration;
        }): Promise<{
            agent: AgentInfo;
            summary: string;
        }>;
    };
    /** This app's instances there: `{node, instances}`. */
    status(): Promise<{
        node: string;
        instances: Array<Record<string, unknown>>;
    }>;
    /** The log ring of this app's `role` there. */
    logs(role: string, opts?: {
        sinceSeq?: number;
    }): Promise<{
        lines: LogLine[];
        next_seq: number;
        truncated: boolean;
    }>;
    /** Follow `role`'s log there, in order, until the instance stops or `close()`. */
    follow(role: string, opts?: {
        sinceSeq?: number;
    }): Promise<LogFollow>;
}
/** One node's answer in a fan-out. */
export interface NodeResult<T = any> {
    node: string;
    ok: boolean;
    value?: T;
    error?: Error;
}
/** A fan-out (`app.machines(selector)`): each call runs on every node in parallel. */
export declare class Machines {
    readonly app: App;
    readonly selector: Selector;
    readonly timeoutMs: number;
    constructor(app: App, selector?: Selector, opts?: {
        timeout?: Duration;
    });
    /** The nodes the selector resolves to now (the daemon's verified roster / placement). */
    nodes(): Promise<string[]>;
    /** Run `fn` on every node; each bounded by the per-node timeout; one result per node, in order. */
    each<T>(fn: (m: Machine) => Promise<T>): Promise<NodeResult<T>[]>;
    call<R = any>(method: string, params?: unknown): Promise<NodeResult<R>[]>;
    get panes(): {
        spawn(argv: string[], opts?: {
            cwd?: string;
            env?: Record<string, string>;
            session?: string;
        }): Promise<NodeResult<Pane>[]>;
    };
    get agents(): {
        list(pane?: Pane | string): Promise<NodeResult<AgentInfo[]>[]>;
    };
    status(): Promise<NodeResult<{
        node: string;
        instances: Array<Record<string, unknown>>;
    }>[]>;
    logs(role: string, opts?: {
        sinceSeq?: number;
    }): Promise<NodeResult<{
        lines: LogLine[];
        next_seq: number;
        truncated: boolean;
    }>[]>;
}
declare module "./index.js" {
    interface App {
        /** The service API on `node` (§18): local calls stay local, others go through `remote.call`. */
        machine(node: string, opts?: {
            timeout?: Duration;
        }): Machine;
        /** Fan out over `selector`'s nodes, each bounded by the per-node timeout (§18). */
        machines(selector?: Selector, opts?: {
            timeout?: Duration;
        }): Machines;
    }
}
