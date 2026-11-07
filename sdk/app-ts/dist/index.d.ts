import * as net from "node:net";
/** Frame one JSON message: `Content-Length: N\r\n\r\n<utf-8 body>`. */
export declare function encode(msg: unknown): Buffer;
/** Incremental decoder: feed chunks, get whole parsed messages back. */
export declare class Decoder {
    private buf;
    push(chunk: Buffer | string): unknown[];
}
/** JSON-RPC codes the daemon uses (mmux_proto::ErrorCode). */
export declare const ErrorCodes: {
    readonly ParseError: -32700;
    readonly InvalidRequest: -32600;
    readonly MethodNotFound: -32601;
    readonly InvalidParams: -32602;
    readonly Internal: -32603;
    readonly PermissionDenied: -32001;
    readonly Timeout: -32002;
    readonly NotFound: -32003;
    readonly Busy: -32004;
    readonly RelayDown: -32005;
};
/** A failed call: `code`, and `data.reason` for fleet failures (CONTRACTS §13). */
export declare class RpcError extends Error {
    code: number;
    data?: unknown;
    constructor(code: number, message: string, data?: unknown);
    /** `data.reason` (`no_instance`, `denied`, `grant_missing`, …), if any. */
    get reason(): string | undefined;
    /** `request` retries these with the same key. */
    get retryable(): boolean;
}
export interface CallOpts {
    /** Reject with `Timeout` after this many ms (no limit by default). */
    timeoutMs?: number;
}
export type NotificationHandler = (method: string, params: unknown) => void;
/** JSON-RPC 2.0 over a unix socket with Content-Length framing. Real (f01c). */
export declare class Client {
    private sock;
    private nextId;
    private pending;
    private handlers;
    private dec;
    private closed;
    private constructor();
    /** Connect to `path` (default `$MMUX_APP_SOCKET`). */
    static connect(path?: string | undefined): Promise<Client>;
    get isClosed(): boolean;
    /** Call `method`; resolves with `result`, rejects with an `RpcError`. */
    call<R = unknown>(method: string, params?: unknown, opts?: CallOpts): Promise<R>;
    /** Send a notification (no reply). */
    notify(method: string, params?: unknown): void;
    /** Daemon → service notifications (`bus.request`, `bus.signal`, `kv.changed`, `stream.incoming`). */
    onNotification(h: NotificationHandler): () => void;
    close(): void;
    private dispatch;
    private fail;
}
/** ms, or `"250ms"` / `"30s"` / `"5m"` / `"1h"`. */
export type Duration = number | string;
/** `"250ms"`, `"30s"`, `"5m"`, `"1h"`, a bare number string, or a number → ms; undefined if bad. */
export declare function parseDuration(d: Duration): number | undefined;
/** Where a request or signal goes: a role of this app, a node, or the Mac. */
export type Target = {
    role: string;
} | {
    node: string;
} | "mac";
export interface RequestOpts {
    /** Overall deadline including retries (default 30 s). */
    timeout?: Duration;
    /** Idempotency key; one is minted when absent and reused across retries. */
    key?: string;
    durable?: boolean;
}
export interface SignalOpts {
    durable?: boolean;
    ttl?: Duration;
    key?: string;
}
/** An inbound bus message (`bus.request` / `bus.signal` notification `msg`). */
export interface InboundMsg<D = unknown> {
    id: string;
    topic: string;
    from: string;
    app?: string;
    role?: string;
    key?: string;
    data: D;
}
export type RequestHandler<D = unknown, R = unknown> = (msg: InboundMsg<D>) => R | Promise<R>;
export type SignalHandler<D = unknown> = (msg: InboundMsg<D>) => void | Promise<void>;
export interface KeepAlive {
    stop(): void;
}
export interface KvEntry<V = unknown> {
    key: string;
    value: V;
    rev: number;
}
/** Per-app KV (`app.kv`) or the fleet-wide one (`app.fleetKv`), CONTRACTS §8.1. */
export interface Kv {
    get<V = unknown>(key: string): Promise<KvEntry<V> | null>;
    put(key: string, value: unknown, opts?: {
        ifRev?: number;
    }): Promise<number>;
    del(key: string, opts?: {
        ifRev?: number;
    }): Promise<void>;
    list<V = unknown>(prefix?: string): Promise<KvEntry<V>[]>;
    watch(prefix: string, cb: (e: KvEntry | {
        key: string;
        deleted: true;
        rev: number;
    }) => void): Promise<() => void>;
}
export interface QueueItem<D = unknown> {
    id: string;
    data: D;
    key?: string;
    attempts: number;
    lease_until_ms?: number;
}
/** Durable queue with leases (`app.queue(name)`), CONTRACTS §8.2. */
export interface Queue {
    readonly name: string;
    put(data: unknown, opts?: {
        key?: string;
        ttl?: Duration;
    }): Promise<string>;
    claim<D = unknown>(opts?: {
        max?: number;
        lease?: Duration;
    }): Promise<QueueItem<D>[]>;
    heartbeat(id: string, lease?: Duration): Promise<void>;
    ack(id: string): Promise<void>;
    nack(id: string, opts?: {
        delay?: Duration;
    }): Promise<void>;
    list<D = unknown>(): Promise<QueueItem<D>[]>;
    stats(): Promise<{
        ready: number;
        leased: number;
        dead: number;
    }>;
}
export interface Panes {
    spawn(argv: string[], opts?: {
        cwd?: string;
        env?: Record<string, string>;
        session?: string;
    }): Promise<{
        pane: number;
        address: string;
    }>;
}
export interface Agents {
    waitDone(pane: number, opts?: {
        timeout?: Duration;
    }): Promise<unknown>;
}
export interface Secrets {
    get(name: string): Promise<string>;
}
export interface Stream {
    readonly name: string;
    readonly socket: net.Socket;
}
export interface Streams {
    open(to: Target, name: string): Promise<Stream>;
    accept(name: string, cb: (s: Stream & {
        from: string;
    }) => void): void;
}
/** SDK name sent in `app.hello`. */
export declare const SDK_NAME = "ts";
/** One service instance (`new App()` reads `MMUX_*` from the environment, §7.1). */
export declare class App {
    readonly app: string;
    readonly node: string;
    readonly role: string;
    readonly version: string;
    readonly socketPath: string | undefined;
    /** `[config]` values from `app.hello` (empty until f32 connects). */
    config: Record<string, unknown>;
    constructor(env?: NodeJS.ProcessEnv);
    request<R = unknown>(target: Target, topic: string, data?: unknown, opts?: RequestOpts): Promise<R>;
    signal(target: Target | null, topic: string, data?: unknown, opts?: SignalOpts): Promise<{
        id: string;
        queued: boolean;
    }>;
    serve<D = unknown, R = unknown>(pattern: string, handler: RequestHandler<D, R>): Promise<void>;
    on<D = unknown>(pattern: string, handler: SignalHandler<D>): Promise<void>;
    keepAlive(target: Target, topic: string, data: unknown, every: Duration): KeepAlive;
    newKey(): string;
    get kv(): Kv;
    get fleetKv(): Kv;
    queue(name: string): Queue;
    get panes(): Panes;
    get agents(): Agents;
    get secrets(): Secrets;
    get streams(): Streams;
    /** Run `fn` forever (errors are logged, then it runs again after a backoff). */
    loop(fn: () => Promise<void> | void): Promise<never>;
    sleep(d: Duration): Promise<void>;
    log(level: "trace" | "debug" | "info" | "warn" | "error", msg: string): Promise<void>;
}
