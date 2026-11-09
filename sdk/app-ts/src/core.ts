// f51: the SDK's leaf module: values every other module needs (errors, durations), imported by
// index.ts, remote.ts and agents.ts. It imports nothing from them, so the per-module build has no ESM
// cycle (`Cannot access 'RpcError' before initialization`). index.ts re-exports all of it.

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
} as const;

/** `mmux_proto::ErrorCode` in snake_case: what `data.code` carries and `bus.respond` `err.code` takes. */
export type ErrorKind =
  | "not_found"
  | "invalid_params"
  | "permission_denied"
  | "internal"
  | "busy"
  | "unknown_method"
  | "relay_down"
  | "timeout";

const KIND_OF_NUMBER: Record<number, ErrorKind> = {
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
const NUMBER_OF_KIND: Record<ErrorKind, number> = {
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
  constructor(
    public code: number,
    message: string,
    public data?: unknown,
  ) {
    super(message);
    this.name = "RpcError";
  }

  /** An error to throw from a `serve` handler: `RpcError.of("not_found", "no such bead", "no_instance")`. */
  static of(kind: ErrorKind, message: string, reason?: string): RpcError {
    return new RpcError(NUMBER_OF_KIND[kind] ?? ErrorCodes.Internal, message, reason ? { code: kind, reason } : { code: kind });
  }

  /** The `ErrorCode` name: `data.code` first (f16 mapping), else from the number. */
  get kind(): ErrorKind {
    const c = (this.data as { code?: unknown } | undefined)?.code;
    if (typeof c === "string" && c in NUMBER_OF_KIND) return c as ErrorKind;
    return KIND_OF_NUMBER[this.code] ?? "internal";
  }

  /** `data.reason` (`no_instance`, `denied`, `grant_missing`, …), if any. */
  get reason(): string | undefined {
    const d = this.data as { reason?: unknown } | undefined;
    return typeof d?.reason === "string" ? d.reason : undefined;
  }

  /** `request` retries these with the same key (CONTRACTS §7.4). */
  get retryable(): boolean {
    const k = this.kind;
    return k === "relay_down" || k === "timeout" || k === "busy";
  }
}

/** ms, or `"250ms"` / `"30s"` / `"5m"` / `"1h"`. */
export type Duration = number | string;

/** `"250ms"`, `"30s"`, `"5m"`, `"1h"`, a bare number string, or a number → ms; undefined if bad. */
export function parseDuration(d: Duration): number | undefined {
  if (typeof d === "number") return Number.isFinite(d) && d >= 0 ? d : undefined;
  const m = /^\s*(\d+)\s*(ms|s|m|h)?\s*$/.exec(d);
  if (!m) return undefined;
  const n = Number(m[1]);
  return n * ({ ms: 1, s: 1_000, m: 60_000, h: 3_600_000 }[m[2] ?? "ms"] ?? 1);
}
