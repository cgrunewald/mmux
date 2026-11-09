// mmux SDK for JS key bindings (harness/apps/CONTRACTS.md §19.5, docs/js.md). Evaluated once per
// context with the two native functions; installs the frozen globals `mmux` and `console`.
(function (host, log) {
  "use strict";

  const UNITS = { ms: 1, s: 1000, m: 60000, h: 3600000 };
  // 250 | "250ms" | "30s" | "5m" → milliseconds
  const ms = (d) => {
    if (d == null) return 0;
    if (typeof d === "number") return Math.max(0, Math.floor(d));
    const m = /^(\d+(?:\.\d+)?)\s*(ms|s|m|h)?$/.exec(String(d).trim());
    if (!m) throw new TypeError(`bad duration ${String(d)} (use ms or "30s" / "5m")`);
    return Math.floor(Number(m[1]) * UNITS[m[2] ?? "ms"]);
  };
  const nonEmpty = (v, what) => {
    if (typeof v !== "string" || v === "") throw new TypeError(`${what} must be a non-empty string`);
    return v;
  };
  // bus target (§6.2): "mac" | "<node>" | {node} | {app, role} → "role:<app>/<role>" | null (signals: broadcast)
  const target = (to) => {
    if (to == null) return null;
    if (typeof to === "string") return to;
    if (typeof to === "object" && typeof to.role === "string" && typeof to.app === "string") return `role:${to.app}/${to.role}`;
    if (typeof to === "object" && typeof to.node === "string") return to.node;
    throw new TypeError("target: \"mac\", a node name, {node} or {app, role}");
  };
  const text = (args) =>
    args
      .map((x) => {
        if (typeof x === "string") return x;
        if (x instanceof Error) return `${x.name}: ${x.message}`;
        try {
          const j = JSON.stringify(x);
          return j === undefined ? String(x) : j;
        } catch (_) {
          return String(x);
        }
      })
      .join(" ");

  // One machine: call(method, params, map, opts) → Promise<map(result)>. `node` null = local.
  const one = (node) => (method, params, map, opts) => {
    const t = ms(opts.timeout);
    const args = { node, method, params };
    if (t > 0) args.timeout_ms = t + (method === "bus.publish" ? 5000 : 0);
    return host("call", args).then(map);
  };

  // Several machines: the same call on each → [{node, ok, value} | {node, ok: false, error: {code, message}}].
  // Unreachable machines are reported, never dropped (§18.1).
  const fan = (nodes) => (method, params, map, opts) =>
    Promise.all(
      nodes.map((n) =>
        one(n)(method, params, map, opts).then(
          (value) => ({ node: n, ok: true, value }),
          (e) => ({ node: n, ok: false, error: { code: (e && e.code) || "internal", message: String((e && e.message) || e) } }),
        ),
      ),
    );

  // The machine API (§18: the same on every machine; identity = the user).
  const api = (call, extra) => {
    const c = (method, params, map, opts) => call(method, params ?? {}, map ?? ((v) => v), opts ?? {});
    const sid = (id) => nonEmpty(id, "session id");
    const list = (r) => (Array.isArray(r) ? r : (r && (r.sessions || r.instances)) || []);
    return Object.freeze({
      ...(extra || {}),
      call: (method, params, opts) => c(nonEmpty(method, "method"), params, null, opts),
      request: (to, topic, data, opts = {}) =>
        c("bus.publish", { topic: nonEmpty(topic, "topic"), kind: "request", to: target(to), data: data ?? null, timeout_ms: ms(opts.timeout) },
          (r) => (r && "reply" in r ? r.reply : null), opts),
      signal: (to, topic, data, opts = {}) =>
        c("bus.publish", { topic: nonEmpty(topic, "topic"), kind: "signal", to: target(to), data: data ?? null, durable: !!opts.durable, ttl_ms: ms(opts.ttl) },
          (r) => ({ id: (r && r.id) || null, queued: !!(r && r.queued) }), opts),
      agents: Object.freeze({
        list: (filter = {}, opts) => c("agents.sessions.list", filter, list, opts),
        get: (id, opts) => c("agents.sessions.get", { session: sid(id) }, null, opts),
        start: (params, opts) => c("agents.start", params, null, opts),
        send: (id, text, opts) => c("agents.send", { session: sid(id), text: String(text) }, null, opts),
        tag: (id, set = {}, remove = [], opts) => c("agents.tag", { session: sid(id), set, remove }, null, opts),
        approve: (id, permission, opts) => c("agents.approve", { session: sid(id), id: String(permission) }, null, opts),
        deny: (id, permission, opts) => c("agents.deny", { session: sid(id), id: String(permission) }, null, opts),
        interrupt: (id, opts) => c("agents.interrupt", { session: sid(id) }, null, opts),
        stop: (id, opts) => c("agents.stop", { session: sid(id) }, null, opts),
        release: (id, opts) => c("agents.release", { session: sid(id) }, null, opts),
      }),
      panes: Object.freeze({
        list: (opts) => c("session.list", {}, (r) => (r && r.sessions) || [], opts),
        spawn: (params, opts) => c("pane.spawn", params, null, opts),
        write: (pane, data, opts) => c("pane.write", { pane: nonEmpty(pane, "pane"), bytes: String(data) }, null, opts),
        kill: (pane, opts) => c("pane.kill", { pane: nonEmpty(pane, "pane") }, null, opts),
      }),
      apps: Object.freeze({
        status: (app, opts) => c("app.status", app == null ? {} : { app: String(app) }, list, opts),
        logs: (app, role, o = {}) => c("app.logs", { app: nonEmpty(app, "app"), role: nonEmpty(role, "role"), since_seq: o.since_seq || 0, max_bytes: o.max_bytes || 65536 }, null, o),
        restart: (app, role, opts) => c("app.restart", role == null ? { app: nonEmpty(app, "app") } : { app, role }, null, opts),
      }),
    });
  };

  const machine = (node) => api(one(node == null || node === "" ? null : String(node)), { node: node == null || node === "" ? null : String(node) });
  const machines = (selector) => {
    const nodes = host("nodes", { selector: selector ?? "*" });
    return api(fan(nodes), { nodes: Object.freeze(nodes.slice()) });
  };

  const mmux = Object.freeze({
    commands: Object.freeze({
      run: (commands) => host("commands.run", { commands }),
      list: (source) => host("commands.list", source == null ? {} : { source: String(source) }),
    }),
    machine,
    machines,
    notify: (title, body) => {
      host("notify", { title: String(title), body: body == null ? "" : String(body) });
    },
    state: () => host("state"),
    prompt: (title, placeholder) => host("prompt", { title: String(title), placeholder: placeholder == null ? "" : String(placeholder) }),
    sleep: (d) => host("sleep", { ms: ms(d) }),
    // the login shell, for the user's own config only (key bindings, hooks, js-files; docs/hooks.md)
    sh: Object.freeze({
      run: (cmd, opts = {}) => {
        const on = typeof opts.onOutput === "function" ? opts.onOutput : null;
        return host("sh.run", { cmd: String(cmd), timeout_ms: ms(opts.timeout), stream: !!on }, on);
      },
    }),
    // the hook sheet and toasts (UI only)
    ui: Object.freeze({
      sheet: (opts = {}) => {
        const id = host("ui.sheet", { opts });
        const op = (name, o) => {
          host("ui.sheet.op", { id, op: name, opts: o ?? null });
        };
        return Object.freeze({
          id,
          update: (o) => op("update", o),
          output: (text) => op("output", { text: String(text) }),
          close: () => op("close"),
          wait: () => host("ui.sheet.wait", { id }),
        });
      },
      toast: (text, opts = {}) => {
        host("ui.toast", { text: String(text), level: opts.level == null ? "info" : String(opts.level) });
      },
    }),
    get context() {
      return host("context");
    },
  });

  const con = (level) => (...a) => {
    log(level, text(a));
  };
  const consoleObj = Object.freeze({ log: con("log"), info: con("info"), warn: con("warn"), error: con("error"), debug: con("debug") });

  Object.defineProperty(globalThis, "mmux", { value: mmux, writable: false, enumerable: false, configurable: false });
  Object.defineProperty(globalThis, "console", { value: consoleObj, writable: false, enumerable: false, configurable: false });
})
