/** Protocol version sent in `hello`. */
export declare const PROTO = 1;
/** Max line (bytes) and conns per driver (§5.4.1); max decoded frame = `MAX_LINK_FRAME`. */
export declare const MAX_LINE: number;
export declare const MAX_CONNS = 64;
export declare const MAX_FRAME: number;
/** Driver-chosen (accepted) conn ids start here so they never collide with the bus's dial ids. */
export declare const ACCEPT_ID_BASE: number;
/** bus → driver: start (driver answers `ready` within 5 s). */
export interface HelloOp {
    op: "hello";
    proto: number;
}
/** driver → bus. `listen` = the bound URL when the driver listens (f15 extension). */
export interface ReadyOp {
    op: "ready";
    name: string;
    caps: Array<"dial" | "listen">;
    listen?: string;
}
/** bus → driver: open connection `conn` to `url` (answer `open` or `closed`). */
export interface DialOp {
    op: "dial";
    conn: number;
    url: string;
    peer: string;
    token?: string;
    proxy?: string;
}
/** bus → driver (only with cap `listen`). */
export interface ListenOp {
    op: "listen";
    url: string;
}
/** driver → bus: the dial succeeded. */
export interface OpenOp {
    op: "open";
    conn: number;
}
/** driver → bus: an inbound connection (listen mode). */
export interface AcceptOp {
    op: "accept";
    conn: number;
    remote: string;
}
/** both ways: one frame, base64. */
export interface FrameOp {
    op: "frame";
    conn: number;
    b64: string;
}
/** bus → driver. */
export interface CloseOp {
    op: "close";
    conn: number;
}
/** driver → bus. */
export interface ClosedOp {
    op: "closed";
    conn: number;
    reason: string;
}
/** driver → bus: into the daemon log (never frame bytes). */
export interface LogOp {
    op: "log";
    level: LogLevel;
    msg: string;
}
export type LogLevel = "trace" | "debug" | "info" | "warn" | "error";
/** What the daemon sends. */
export type BusOp = HelloOp | DialOp | ListenOp | FrameOp | CloseOp;
/** What the driver sends. */
export type DriverOp = ReadyOp | OpenOp | AcceptOp | FrameOp | ClosedOp | LogOp;
export type Op = BusOp | DriverOp;
/** Every op name (§5.4 table order). */
export declare const OPS: readonly ["hello", "ready", "dial", "listen", "open", "accept", "frame", "close", "closed", "log"];
/** Where `dial` goes. `proxy` = `"env"` (`$HTTPS_PROXY`) or `http://host:port`. */
export interface DialTarget {
    url: string;
    peer: string;
    token?: string;
    proxy?: string;
}
/** One connection, as the driver sees it: tell the daemon what happened on it. */
export interface Conn {
    readonly id: number;
    /** The dial succeeded (`open`). Accepted conns are open already. */
    open(): void;
    /** Bytes to the daemon (`frame`); > `MAX_FRAME` closes the conn. */
    frame(bytes: Uint8Array): void;
    /** The connection ended (`closed{reason}`); later calls are ignored. */
    closed(reason: string): void;
    readonly isClosed: boolean;
}
/** What `dial` returns (and `accept` takes): the daemon's side of the conn. */
export interface ConnHandler {
    /** A frame from the daemon. */
    send(bytes: Uint8Array): void;
    /** The daemon closed the conn (or it was closed for a protocol error). */
    close(): void;
}
export interface DriverSpec {
    /** Sent in `ready`. */
    name: string;
    /** Before `ready` (e.g. bind a listener); a returned string is `ready.listen` (the bound URL). */
    start?(): string | void | Promise<string | void>;
    dial(target: DialTarget, conn: Conn): ConnHandler | Promise<ConnHandler>;
    /** Listen mode (adds cap `listen`): call `accept(remote, handler)` per inbound connection. */
    listen?(url: string, accept: (remote: string, handler: ConnHandler) => Conn): void | Promise<void>;
}
export interface DriverOpts {
    /** Default stdin / stdout (then stdout is reserved: `console.log` goes to stderr). */
    input?: NodeJS.ReadableStream;
    output?: NodeJS.WritableStream;
    /** Exit the process when the input ends (default: true on real stdio). */
    exitOnEnd?: boolean;
}
export interface Driver {
    /** A `log` op into the daemon log. Never put frame bytes in it. */
    log(level: LogLevel, msg: string): void;
    /** Resolves when the input ends (every conn handler was closed). */
    done: Promise<void>;
    /** Live conn ids. */
    conns(): number[];
}
/** Run a driver on stdin/stdout (or `opts.input` / `opts.output`). */
export declare function driver(spec: DriverSpec, opts?: DriverOpts): Driver;
