// mmux app web panel bridge (harness/apps/CONTRACTS.md §12.2), injected at document start into
// every app panel (WKUserScript, main frame only) by app/Sources/MmuxUI/WebPanel.swift, which
// replaces the `/*@MMUX_INIT@*/` marker with `{name, panel, theme, scheme}` (JSON).
// The page talks to its own app only: the Mac side (mmux-ffi webpanel.rs) ignores any app name
// the page claims and uses the panel's (Swift passes the panel id from the tab, never from here).
//
//   mmux.app.name / .panel / .theme            theme = CSS variable map ("mmux:theme" event on change)
//   mmux.app.request(role, topic, data, {timeout, key}) -> Promise   (core default 10 s, max 60 s)
//   mmux.app.subscribe(pattern, cb) -> unsubscribe                   (unsubscribe.ready: Promise)
//   mmux.app.status() -> Promise<{instances}>
//   mmux.app.focusPane({node, pane}) · mmux.app.openExpose(name) · mmux.app.notify(title, body)
//   mmux.app.context() -> Promise<{workspace: {id, index, name}, pane: {node, pane} | null,
//     worktree: {node, path, branch?} | null, panel: {app, panel}}>   (the window showing the panel)
//   mmux.app.onContext(cb) -> unsubscribe   cb(context) now and on every change (coalesced, ≥ 150 ms apart)
//   mmux.app.commands.run(commands, {context}) -> Promise<{ok, results, node}>   (f63, §19.3: grant
//     ui.commands on the Mac, its allowlist; forbidden commands are refused whatever the grant)
//   mmux.app.blobs.url(id) -> "mmux-app://<app>/_blob/<id>"   (an <img>/<video> src; docs/apps.md §16)
//
// Transport: webkit.messageHandlers.mmuxApp.postMessage({id, op, args}); replies
// window.__mmuxAppReply(id, ok, value); events window.__mmuxAppEvent(sub, msg);
// context changes window.__mmuxAppContext(context) (after `context [{watch: true}]`);
// theme window.__mmuxAppTheme(vars, scheme); panel closed window.__mmuxAppClosed().
// Errors: {code: "denied"|"timeout"|"not_found"|"relay_down"|"invalid"|"busy"|"internal", message, origin: "service"|"bus"|"bridge", reason?}.
// window.mmux, mmux.app and the window.__mmuxApp* hooks are frozen / non-writable.
(function (init) {
  "use strict";
  if (!init || (window.mmux && window.mmux.app)) return;
  var DEFAULT_TIMEOUT = 30000;
  var handler = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.mmuxApp;
  // bound now, before any page script runs: a page that later replaces webkit.* can't redirect us
  var send = handler ? handler.postMessage.bind(handler) : null;
  var setTimer = window.setTimeout.bind(window);
  var clearTimer = window.clearTimeout.bind(window);
  var pending = new Map(); // id -> {resolve, reject, timer}
  var subs = new Map(); // core sub id -> callback
  var nextId = 1;
  var closed = false;
  var ctxCbs = []; // onContext listeners ({cb}: the same function may be added twice)
  // the core pushes changes once context [{watch: true}] is sent; it stays on for the page's life
  // (no watch: false: two calls race in the core, so a quick off/on could end up off)
  var ctxOn = false;
  var ctxLast = null; // the newest context (kept current while no one listens)

  function err(code, message, details) {
    var error = { code: code, message: String(message), origin: (details && details.origin) || "bridge" };
    if (details && typeof details.reason === "string") error.reason = details.reason;
    return Object.freeze(error);
  }

  function freezeVars(v) {
    var o = {};
    if (v && typeof v === "object") Object.keys(v).forEach(function (k) { o[k] = String(v[k]); });
    return Object.freeze(o);
  }

  var theme = freezeVars(init.theme);
  var scheme = init.scheme === "light" ? "light" : "dark";

  // --mmux-<name> on <html> (inline: wins over the page's :root rules) + color-scheme for system colours
  function applyTheme() {
    var r = document.documentElement;
    if (!r) return false;
    Object.keys(theme).forEach(function (k) { r.style.setProperty("--mmux-" + k, theme[k]); });
    r.style.setProperty("color-scheme", scheme);
    return true;
  }
  if (!applyTheme()) {
    var mo = new MutationObserver(function () { if (applyTheme()) mo.disconnect(); });
    mo.observe(document, { childList: true });
  }

  function call(op, args, timeoutMs) {
    return new Promise(function (resolve, reject) {
      if (closed) return reject(err("internal", "panel closed"));
      if (!send) return reject(err("internal", "mmux bridge unavailable"));
      var id = nextId++;
      var timer = setTimer(function () {
        if (pending.delete(id)) reject(err("timeout", op + " timed out after " + timeoutMs + " ms"));
      }, timeoutMs);
      pending.set(id, { resolve: resolve, reject: reject, timer: timer });
      try {
        send({ id: id, op: op, args: args });
      } catch (e) {
        pending.delete(id);
        clearTimer(timer);
        reject(err("invalid", "arguments are not serializable: " + (e && e.message ? e.message : e)));
      }
    });
  }

  function request(role, topic, data, opts) {
    if (typeof role !== "string" || typeof topic !== "string") {
      return Promise.reject(err("invalid", "request(role, topic, data, {timeout, key})"));
    }
    var o = {};
    var timeout = DEFAULT_TIMEOUT;
    if (opts && typeof opts === "object") {
      // Match webpanel.rs before arming the backstop. Oversized JS timers can fire immediately.
      if (typeof opts.timeout === "number" && opts.timeout > 0) {
        o.timeout = Math.max(1, Math.min(60000, Math.floor(opts.timeout)));
        timeout = o.timeout;
      }
      if (typeof opts.key === "string") o.key = opts.key;
    }
    // core answers `timeout` itself; the page-side timer is the backstop
    return call("request", [role, topic, data === undefined ? null : data, o], timeout + (o.timeout ? 1000 : 0));
  }

  function subscribe(pattern, cb) {
    if (typeof pattern !== "string" || typeof cb !== "function") throw err("invalid", "subscribe(pattern, callback)");
    var sub = null;
    var dropped = false;
    var ready = call("subscribe", [pattern], DEFAULT_TIMEOUT).then(function (v) {
      sub = v && v.sub;
      if (dropped) { call("unsubscribe", [sub], DEFAULT_TIMEOUT).catch(function () {}); return sub; }
      subs.set(sub, cb);
      return sub;
    });
    ready.catch(function () {}); // no unhandled rejection when the page ignores .ready
    var unsubscribe = function () {
      if (dropped) return;
      dropped = true;
      if (sub !== null) {
        subs.delete(sub);
        call("unsubscribe", [sub], DEFAULT_TIMEOUT).catch(function () {});
      }
    };
    unsubscribe.ready = ready;
    return Object.freeze(unsubscribe);
  }

  function emitContext(v, only) {
    ctxLast = v;
    (only ? [only] : ctxCbs.slice()).forEach(function (l) {
      if (ctxCbs.indexOf(l) < 0) return;
      try { l.cb(v); } catch (e) { setTimer(function () { throw e; }, 0); }
    });
  }

  function onContext(cb) {
    if (typeof cb !== "function") throw err("invalid", "onContext(callback)");
    var l = { cb: cb };
    ctxCbs.push(l);
    if (!ctxOn) {
      ctxOn = true;
      call("context", [{ watch: true }], DEFAULT_TIMEOUT).then(function (v) {
        if (ctxLast === null) emitContext(v); // a push that beat this reply is newer
      }, function () { ctxOn = false; });
    } else if (ctxLast !== null) {
      setTimer(function () { emitContext(ctxLast, l); }, 0);
    }
    return Object.freeze(function () {
      var i = ctxCbs.indexOf(l);
      if (i >= 0) ctxCbs.splice(i, 1);
    });
  }

  var app = {
    request: request,
    subscribe: subscribe,
    status: function () { return call("status", [], DEFAULT_TIMEOUT); },
    focusPane: function (target) { return call("focusPane", [target || null], DEFAULT_TIMEOUT); },
    openExpose: function (name) { return call("openExpose", [String(name)], DEFAULT_TIMEOUT); },
    notify: function (title, body) { return call("notify", [String(title), body === undefined ? "" : String(body)], DEFAULT_TIMEOUT); },
    context: function () { return call("context", [], DEFAULT_TIMEOUT); },
    onContext: onContext,
    commands: Object.freeze({ // f63
      run: function (commands, opts) { // f63
        var list = typeof commands === "string" ? [commands] : commands; // f63
        if (!Array.isArray(list) || list.some(function (c) { return typeof c !== "string"; })) return Promise.reject(err("invalid", "commands.run(commands: string | string[], {context})")); // f63
        return call("commands.run", [list, opts && opts.context !== undefined ? opts.context : null], DEFAULT_TIMEOUT); // f63
      }, // f63
    }), // f63
    blobs: Object.freeze({
      url: function (id) {
        if (!/^sha256-[0-9a-f]{64}$/.test(String(id))) throw new TypeError("blobs.url(id): id is sha256-<64 hex>");
        return "mmux-app://" + String(init.name) + "/_blob/" + String(id);
      },
    }),
  };
  Object.defineProperty(app, "name", { value: String(init.name), enumerable: true });
  Object.defineProperty(app, "panel", { value: String(init.panel), enumerable: true });
  Object.defineProperty(app, "theme", { get: function () { return theme; }, enumerable: true });
  Object.freeze(app);

  function hook(name, fn) {
    Object.defineProperty(window, name, { value: fn, writable: false, configurable: false, enumerable: false });
  }
  Object.defineProperty(window, "mmux", { value: Object.freeze({ app: app }), writable: false, configurable: false, enumerable: true });

  hook("__mmuxAppReply", function (id, ok, value) {
    var p = pending.get(id);
    if (!p) return;
    pending.delete(id);
    clearTimer(p.timer);
    if (ok) p.resolve(value);
    else p.reject(err(value && value.code ? value.code : "internal", value && value.message ? value.message : "failed", value));
  });
  hook("__mmuxAppEvent", function (sub, msg) {
    var cb = subs.get(sub);
    if (!cb) return;
    try { cb(msg); } catch (e) { setTimer(function () { throw e; }, 0); }
  });
  hook("__mmuxAppContext", function (v) {
    if (ctxOn && v && typeof v === "object") emitContext(v);
  });
  hook("__mmuxAppTheme", function (vars, sch) {
    theme = freezeVars(vars);
    scheme = sch === "light" ? "light" : "dark";
    applyTheme();
    window.dispatchEvent(new CustomEvent("mmux:theme", { detail: theme }));
  });
  hook("__mmuxAppClosed", function () {
    closed = true;
    pending.forEach(function (p) { clearTimer(p.timer); p.reject(err("internal", "panel closed")); });
    pending.clear();
    subs.clear();
    ctxCbs = [];
    ctxOn = false;
  });
})(/*@MMUX_INIT@*/null);
