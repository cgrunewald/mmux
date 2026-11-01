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
export type Permission = "git.read" | "git.write" | "pane.read" | "pane.write" | "pane.spawn" | "fs.read" | "net";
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
/** Topic pattern: exact, `prefix.*`, or `*` (same rule as the host). */
export declare function topicMatches(pattern: string, topic: string): boolean;
export declare class Plugin {
    private commands;
    private views;
    private events;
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
    /** Runs during `initialize`; throwing fails the handshake. */
    onInitialize(h: (init: InitializeParams, plugin: Plugin) => Awaitable<void>): this;
    /** Call a host method (any daemon method your permissions allow). */
    call<T = unknown>(method: string, params?: unknown): Promise<T>;
    notify(level: NotifyLevel, text: string): void;
    viewUpdate(id: string): void;
    decorate(pane: string, badge: string | null): Promise<void>;
    subscribe(topics: string[]): Promise<void>;
    readFile(path: string): Promise<FsReadResult>;
    private send;
    private dispatch;
    private onRequest;
    private onEventMsg;
    /** Serve until `shutdown` or EOF. Resolves when done. */
    run(input?: Readable, output?: Writable): Promise<void>;
}
export {};
