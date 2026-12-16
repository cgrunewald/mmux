// Run mmux commands in the UI (CONTRACTS §19.3; bead f63). The same surface as the Rust SDK's
// `mmux_app_sdk::commands`. MIT.
//
//   await app.commands.run("split right; focus left")          the UI node (`mac`), grant ui.commands there
//   await app.machine("studio").commands.run(["zoom"])          another node with a UI (§18)
//   → { ok, results: [{ command, ok, error? }], node }
//
// The target refuses with RpcError kind "permission_denied": reason `grant_missing` (local) /
// `grant_missing_on_target` (remote) without the grant, `denied` for a command outside the
// `ui.commands:<verb>` allowlist or one apps can never run (install-cli, exec-and-forget, apps
// consent, …). kind "not_found" reason `no_ui`: no mmux app is open on that node.
//
// No imports: index.ts and remote.ts hand it a port (one bundled file, no module cycle).

/** The node `app.commands` targets: the Mac (the fleet's UI node; the relay names it `mac`). */
export const UI_NODE = "mac";
/** The app-socket method. */
export const UI_COMMANDS_METHOD = "ui.commands.run";

/** One command's outcome. */
export interface CommandResult {
  command: string;
  ok: boolean;
  error?: string | null;
}

/** What a run did. */
export interface RunResult {
  /** Every command ran without an error. */
  ok: boolean;
  results: CommandResult[];
  /** The node whose UI ran them. */
  node: string;
}

/** How a `CommandsApi` reaches its node (`Machine.call`: local or `remote.call`). */
export interface CommandsPort {
  readonly node: string;
  call<R = any>(method: string, params?: unknown): Promise<R>;
}

/** `app.commands` / `app.machine(node).commands`. */
export class CommandsApi {
  constructor(private readonly port: CommandsPort) {}

  /** The node the commands run on. */
  get node(): string {
    return this.port.node;
  }

  /** Run `commands` (each may be a chain `a; b`), in order; stops at the first that fails. */
  async run(commands: string | string[], opts: { context?: unknown } = {}): Promise<RunResult> {
    const list = typeof commands === "string" ? [commands] : commands;
    if (!Array.isArray(list) || list.some((c) => typeof c !== "string")) throw new TypeError("commands.run(commands: string | string[], {context?})");
    const r = await this.port.call<RunResult>(UI_COMMANDS_METHOD, { commands: list, context: opts.context ?? null });
    return { ok: !!r?.ok, results: Array.isArray(r?.results) ? r.results : [], node: typeof r?.node === "string" ? r.node : this.port.node };
  }
}

/**
 * GH #3: what a `[ui] status` handler returns. A plain string still works; return this shape to flag
 * that something needs the user: `attention: true` marks the app's status-bar item and its panels'
 * sidebar rows like a waiting session (the text is what the row says). A later reply without it clears it.
 *
 *   app.serve("factory.summary", () => statusReply(`${n} need you · ${m} in flight`, n > 0));
 */
export interface StatusReply {
  text: string;
  attention?: boolean;
}

/** A `[ui] status` reply: `{text}`, plus `attention: true` when set (see {@link StatusReply}). */
export function statusReply(text: string, attention = false): StatusReply {
  if (typeof text !== "string") throw new TypeError("statusReply(text: string, attention?: boolean)");
  return attention ? { text, attention: true } : { text };
}
