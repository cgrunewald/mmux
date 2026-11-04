import type { Readable, Writable } from "node:stream";
/** Frame one JSON message: `Content-Length: N\r\n\r\n<utf-8 body>`. */
export declare function encode(msg: unknown): Buffer;
/** Incremental decoder: feed chunks, get whole parsed messages back. */
export declare class Decoder {
    private buf;
    push(chunk: Buffer | string): unknown[];
}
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
};
export declare class RpcError extends Error {
    code: number;
    data?: unknown;
    constructor(code: number, message: string, data?: unknown);
}
export declare const API_VERSION = 1;
export type Permission = "git.read" | "git.write" | "pane.read" | "pane.write" | "pane.spawn" | "fs.read" | "net" | "bus.publish";
export type NotifyLevel = "info" | "warn" | "error";
export type ViewKind = "tree" | "list" | "table" | "markdown" | "form";
export interface InitializeParams {
    host: {
        name: string;
        version: string;
    };
    api_version: number;
    plugin: string;
    permissions: Permission[];
}
/** Context passed with commands and view renders. All fields optional. */
export interface Context {
    worktree?: string;
    worktree_path?: string;
    branch?: string;
    session?: string;
    pane?: string;
    [key: string]: unknown;
}
export interface CommandParams<A = unknown> {
    id: string;
    args: A;
    context: Context;
}
export interface ViewRenderParams {
    id: string;
    context: Context;
}
export interface EventParams<D = unknown> {
    topic: string;
    data: D;
}
/** `event` topic that carries a bus signal. */
export declare const BUS_MESSAGE_TOPIC = "bus.message";
export type BusKind = "signal" | "request";
export interface BusMsg<D = unknown> {
    id: string;
    topic: string;
    kind: BusKind;
    /** The node it came from (set by the relay). */
    from: string;
    to: string | null;
    data: D;
    durable: boolean;
    ttl_ms: number;
    sent_ms: number;
    hops: number;
}
export interface PublishOpts {
    /** "request" waits for one reply (needs `to`). Default "signal". */
    kind?: BusKind;
    /** Target node; omitted = broadcast (signals only). */
    to?: string;
    /** Signals only: kept in the daemon's queue until the relay acks it. */
    durable?: boolean;
    ttl_ms?: number;
    /** Requests: 0 / omitted = default (30 s). */
    timeout_ms?: number;
    /**
     * Causality hop count. Inside an `onSignal` / `serve` handler `publish`
     * passes on the incoming message's `hops` (the larger of the two), so a
     * republish loop dies at the relay's MAX_HOPS (4).
     */
    hops?: number;
}
export interface PublishResult<R = unknown> {
    id: string;
    /** Queued durably because no relay was attached. */
    queued: boolean;
    /** Requests: the reply. */
    reply?: R | null;
}
/**
 * Bus pattern match (same grammar as the daemon): segments are literal, `*`
 * (exactly one segment) or a final `**` (one or more remaining segments).
 */
export declare function busTopicMatches(pattern: string, topic: string): boolean;
/** [literal segments, total segments]: higher wins when several serve patterns match. */
export declare function patternSpecificity(pattern: string): [number, number];
export interface FsReadResult {
    content: string;
    size: number;
    truncated: boolean;
}
export interface Action {
    /** A declared command id. */
    command: string;
    args?: unknown;
    title?: string;
}
export interface TreeItem {
    id: string;
    label: string;
    description?: string;
    icon?: string;
    badge?: string;
    expanded?: boolean;
    action?: Action;
    children?: TreeItem[];
}
export interface ListItem {
    id: string;
    label: string;
    description?: string;
    icon?: string;
    badge?: string;
    action?: Action;
}
export interface Column {
    id: string;
    title: string;
    align?: "left" | "center" | "right";
}
export interface Row {
    id: string;
    cells: string[];
    action?: Action;
}
export type FieldInput = {
    type: "text";
    value?: string;
    placeholder?: string;
    multiline?: boolean;
} | {
    type: "number";
    value?: number;
    min?: number;
    max?: number;
} | {
    type: "checkbox";
    value?: boolean;
} | {
    type: "select";
    options: {
        value: string;
        label: string;
    }[];
    value?: string;
};
export type Field = {
    id: string;
    label: string;
    required?: boolean;
} & FieldInput;
interface ViewHeader {
    title?: string;
    actions?: Action[];
}
export type View = ViewHeader & ({
    kind: "tree";
    items: TreeItem[];
} | {
    kind: "list";
    items: ListItem[];
} | {
    kind: "table";
    columns: Column[];
    rows: Row[];
} | {
    kind: "markdown";
    text: string;
} | {
    kind: "form";
    fields: Field[];
    submit: Action;
});
type Awaitable<T> = T | Promise<T>;
export type CommandHandler = (p: CommandParams, plugin: Plugin) => Awaitable<unknown>;
export type ViewHandler = (p: ViewRenderParams, plugin: Plugin) => Awaitable<View>;
export type EventHandler = (e: EventParams, plugin: Plugin) => Awaitable<void>;
export type SignalHandler = (m: BusMsg, plugin: Plugin) => Awaitable<void>;
export type ServeHandler = (m: BusMsg, plugin: Plugin) => Awaitable<unknown>;
/** Topic pattern: exact, `prefix.*`, or `*` (same rule as the host). */
export declare function topicMatches(pattern: string, topic: string): boolean;
export declare class Plugin {
    private commands;
    private views;
    private events;
    private signals;
    private serves;
    private initHook?;
    private pending;
    private nextId;
    private out?;
    /** Set once `initialize` arrives. */
    init?: InitializeParams;
    command(id: string, h: CommandHandler): this;
    view(id: string, h: ViewHandler): this;
    /** Subscribe to topics matching `pattern` and handle them. */
    onEvent(pattern: string, h: EventHandler): this;
    /** Handle bus signals whose topic matches `pattern` (bus grammar). */
    onSignal(pattern: string, h: SignalHandler): this;
    /**
     * Answer bus requests whose topic matches `pattern` (bus grammar; the most
     * specific match wins). The return value is the reply; a throw is the error.
     */
    serve(pattern: string, h: ServeHandler): this;
    /** Runs during `initialize`; throwing fails the handshake. */
    onInitialize(h: (init: InitializeParams, plugin: Plugin) => Awaitable<void>): this;
    /** Call a host method (any daemon method your permissions allow). */
    call<T = unknown>(method: string, params?: unknown): Promise<T>;
    notify(level: NotifyLevel, text: string): void;
    viewUpdate(id: string): void;
    decorate(pane: string, badge: string | null): Promise<void>;
    subscribe(topics: string[]): Promise<void>;
    /** Publish on the bus (needs `bus.publish`). `{kind: "request", to}` resolves with the reply in `reply`. */
    publish<R = unknown>(topic: string, data?: unknown, opts?: PublishOpts): Promise<PublishResult<R>>;
    readFile(path: string): Promise<FsReadResult>;
    private send;
    private dispatch;
    private onRequest;
    private onEventMsg;
    /** Serve until `shutdown` or EOF. Resolves when done. */
    run(input?: Readable, output?: Writable): Promise<void>;
}
export {};
