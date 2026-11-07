// @mmux/link-sdk: write a custom mmux link driver in TypeScript (harness/apps/CONTRACTS.md §5.4).
// mmuxd starts the driver (sha256-pinned, with consent) and speaks newline-delimited JSON on its
// stdin/stdout; stderr goes to the daemon log. The driver only moves frames: resume, signatures,
// rules and dedupe stay in the daemon's session layer.
//
//   import { driver } from "@mmux/link-sdk";
//   driver({ name: "tcp", async dial(target, conn) { ...; conn.open(); sock.on("data", (b) => conn.frame(b)); } });
//
// f01c: the op types and the `driver()` signature; `driver()` throws `not implemented` until f32.

/** Protocol version sent in `hello`. */
export const PROTO = 1;

/** Max line (bytes) and frame limits (§5.4.1). */
export const MAX_LINE = 2 * 1024 * 1024;
export const MAX_CONNS = 64;

// ------------------------------------------------------------------ ops (§5.4)

/** bus → driver: start (driver answers `ready` within 5 s). */
export interface HelloOp {
  op: "hello";
  proto: number;
}
/** driver → bus. */
export interface ReadyOp {
  op: "ready";
  name: string;
  caps: Array<"dial" | "listen">;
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
  level: "trace" | "debug" | "info" | "warn" | "error";
  msg: string;
}

/** What the daemon sends. */
export type BusOp = HelloOp | DialOp | ListenOp | FrameOp | CloseOp;
/** What the driver sends. */
export type DriverOp = ReadyOp | OpenOp | AcceptOp | FrameOp | ClosedOp | LogOp;
export type Op = BusOp | DriverOp;

/** Every op name (§5.4 table order). */
export const OPS = ["hello", "ready", "dial", "listen", "open", "accept", "frame", "close", "closed", "log"] as const;

// ------------------------------------------------------------------ driver API

/** Where `dial` goes. */
export interface DialTarget {
  url: string;
  peer: string;
  token?: string;
  proxy?: string;
}

/** One connection, as the driver sees it. */
export interface Conn {
  readonly id: number;
  /** The dial succeeded (`open`). */
  open(): void;
  /** Send bytes to the daemon (`frame`). */
  frame(bytes: Uint8Array): void;
  /** The connection ended (`closed{reason}`). */
  closed(reason: string): void;
  /** Bytes from the daemon (`frame`). */
  onFrame(cb: (bytes: Uint8Array) => void): void;
  /** The daemon closed it (`close`). */
  onClose(cb: () => void): void;
}

export interface DriverSpec {
  /** Sent in `ready`. */
  name: string;
  dial(target: DialTarget, conn: Conn): void | Promise<void>;
  /** Listen mode (adds cap `listen`); call `accept` per inbound connection. */
  listen?(url: string, accept: (remote: string) => Conn): void | Promise<void>;
  log?(level: LogOp["level"], msg: string): void;
}

export interface DriverOpts {
  input?: NodeJS.ReadableStream;
  output?: NodeJS.WritableStream;
}

/** Run a driver on stdin/stdout. */
export function driver(spec: DriverSpec, opts: DriverOpts = {}): Promise<void> {
  void [spec, opts];
  throw new Error("not implemented (f32)"); // stub: f32
}
