// mmux herdr runtime prelude. Evaluated once per realm as a script; receives the private `host` object and
// returns the `rt` object the Rust side drives. Installs globals: console, localStorage, sessionStorage, window,
// process, fetch. Deliberately does NOT define setTimeout / setInterval / requestAnimationFrame (herdr has none).
(function (host) {
  "use strict";

  const CX = Symbol("mmux.cx");
  const timerCbs = new Map(); // timer id -> () => void
  const fetches = new Map(); // fetch id -> { res, rej }
  const viewCopy = new WeakMap(); // View instance -> copy id

  function stale(msg) {
    const e = new Error(msg);
    e.mmuxStale = true;
    return e;
  }

  // ---------------- View ----------------
  class View {
    constructor(props) {}
  }

  // ---------------- Task ----------------
  function makeTask(onCancel) {
    const st = { cancelled: false, done: false };
    const task = {
      cancel() {
        if (st.done || st.cancelled) return;
        st.cancelled = true;
        if (onCancel) onCancel();
      },
      is_done() {
        return st.done || st.cancelled;
      },
    };
    return [task, st];
  }

  // ---------------- Context / AsyncContext ----------------
  function check(cx) {
    const s = cx != null ? cx[CX] : undefined;
    if (!s) throw new TypeError("not a Context");
    if (s.kind === "sync") {
      if (s.call !== host.call())
        throw stale(
          "stale Context: a cx is valid only during the host call that produced it (use cx.spawn or cx.timer for later work)"
        );
    } else {
      if (s.build !== host.build()) throw stale("stale AsyncContext: the mod was reloaded");
      if (s.owner !== 0 && !host.alive(s.owner)) throw stale("stale AsyncContext: its view was closed");
      if (s.task && s.task.cancelled) throw stale("stale AsyncContext: its task was cancelled");
    }
    return s;
  }

  function ownerFor(s, opts) {
    if (opts && typeof opts === "object" && "owner" in opts) {
      if (opts.owner === null) return 0;
      const c = viewCopy.get(opts.owner);
      if (c !== undefined) return c;
    }
    return s.owner;
  }

  function makeSync(owner, call) {
    const cx = Object.create(CxProto);
    Object.defineProperty(cx, CX, { value: { kind: "sync", owner, call } });
    return cx;
  }

  function makeAsync(owner, task) {
    const cx = Object.create(CxProto);
    Object.defineProperty(cx, CX, { value: { kind: "async", owner, build: host.build(), task } });
    return cx;
  }

  function settle(r) {
    if (r && typeof r.then === "function") r.then(undefined, (e) => host.report(e));
  }

  function addTimer(cx, ms, handler, opts, repeat) {
    const s = check(cx);
    if (typeof handler !== "function") throw new TypeError("timer handler must be a function");
    const owner = ownerFor(s, opts);
    let id = 0;
    const [task, st] = makeTask(() => {
      host.timer_cancel(id);
      timerCbs.delete(id);
    });
    const acx = makeAsync(owner, st);
    id = host.timer_add(owner, Number(ms) || 0, repeat);
    timerCbs.set(id, () => {
      if (!repeat) {
        st.done = true;
        timerCbs.delete(id);
      }
      settle(handler(acx));
    });
    return task;
  }

  const CxProto = {
    __check() {
      return check(this).owner;
    },
    notify(target) {
      const s = check(this);
      if (host.in_render()) throw new Error("cx.notify() during render: notifying a view while it renders is a loop");
      host.notify(s.owner);
    },
    spawn(body, opts) {
      const s = check(this);
      if (typeof body !== "function") throw new TypeError("cx.spawn takes a function");
      const owner = ownerFor(s, opts);
      const [task, st] = makeTask();
      const acx = makeAsync(owner, st);
      let r;
      try {
        r = body(acx);
      } catch (e) {
        st.done = true;
        host.report(e);
        return task;
      }
      Promise.resolve(r).then(
        () => {
          st.done = true;
        },
        (e) => {
          st.done = true;
          if (!st.cancelled) host.report(e);
        }
      );
      return task;
    },
    sleep(ms) {
      const s = check(this);
      return new Promise((res) => {
        const id = host.timer_add(s.owner, Number(ms) || 0, false);
        timerCbs.set(id, () => {
          timerCbs.delete(id);
          res();
        });
      });
    },
    get timer() {
      check(this);
      const cx = this;
      return {
        after: (ms, handler, opts) => addTimer(cx, ms, handler, opts, false),
        every: (ms, handler, opts) => addTimer(cx, ms, handler, opts, true),
      };
    },
    focus_handle() {
      check(this);
      const id = host.focus_new();
      return {
        focus() {
          host.focus_set(id);
        },
        is_focused() {
          return host.focus_get() === id;
        },
        release() {
          return host.focus_release(id);
        },
        get __id() {
          return id;
        },
      };
    },
    stop_propagation() {
      check(this);
      host.stop(true);
    },
    propagate() {
      check(this);
      host.stop(false);
    },
  };

  // ---------------- console ----------------
  function fmt(v) {
    if (typeof v === "string") return v;
    if (v instanceof Error) return v.stack || String(v);
    if (v === undefined) return "undefined";
    if (typeof v === "function") return `[Function ${v.name || "anonymous"}]`;
    if (typeof v === "object" && v !== null) {
      try {
        return JSON.stringify(v);
      } catch {
        return String(v);
      }
    }
    return String(v);
  }
  const log = (level) => (...args) => host.log(level, args.map(fmt).join(" "));
  const console = {
    log: log("info"),
    info: log("info"),
    debug: log("info"),
    warn: log("warn"),
    error: log("error"),
  };

  // ---------------- storage ----------------
  function makeStorage(kind) {
    const s = {
      get length() {
        return host.st_keys(kind).length;
      },
      key(i) {
        const k = host.st_keys(kind)[Number(i)];
        return k === undefined ? null : k;
      },
      getItem(k) {
        return host.st_get(kind, String(k));
      },
      setItem(k, v) {
        host.st_set(kind, String(k), String(v));
      },
      removeItem(k) {
        host.st_remove(kind, String(k));
      },
      clear() {
        host.st_clear(kind);
      },
    };
    if (kind === "local") s.flush = () => Promise.resolve();
    return Object.freeze(s);
  }
  const localStorage = makeStorage("local");
  const sessionStorage = makeStorage("session");

  // ---------------- fetch ----------------
  function fetch(url, opts) {
    return new Promise((res, rej) => {
      const o = opts || {};
      let body = o.body;
      if (body instanceof Uint8Array) body = String.fromCharCode(...body);
      const id = host.fetch_start(String(url), String(o.method || "GET"), JSON.stringify(o.headers || {}), body);
      fetches.set(id, { res, rej });
    });
  }
  function response(r) {
    return Object.freeze({
      status: r.status,
      ok: r.status >= 200 && r.status <= 299,
      url: r.url,
      text: () => Promise.resolve(r.body),
      json: () => Promise.resolve().then(() => JSON.parse(r.body)),
    });
  }

  // ---------------- fs/promises ----------------
  const wrap = (f) => {
    try {
      return Promise.resolve(f());
    } catch (e) {
      return Promise.reject(e);
    }
  };
  const fs = {
    readdir(p, o) {
      return wrap(() => {
        const list = host.fs_readdir(String(p));
        if (o && o.withFileTypes)
          return list.map((d) => ({ name: d.name, isDirectory: () => d.dir, isFile: () => !d.dir }));
        return list.map((d) => d.name);
      });
    },
    readFile(p, enc) {
      return wrap(() => {
        const utf8 = enc === "utf8" || enc === "utf-8" || (enc && (enc.encoding === "utf8" || enc.encoding === "utf-8"));
        const v = host.fs_read(String(p), !!utf8);
        return utf8 ? v : new Uint8Array(v);
      });
    },
    exists(p) {
      return wrap(() => host.fs_exists(String(p)));
    },
    stat(p) {
      return wrap(() => {
        const s = host.fs_stat(String(p));
        return { size: s.size, mtimeMs: s.mtimeMs, isFile: () => s.file, isDirectory: () => s.dir };
      });
    },
  };

  // ---------------- globals ----------------
  const env = host.env();
  const process = Object.freeze({ env, platform: host.platform, arch: host.arch });
  const g = globalThis;
  const def = (k, v) => Object.defineProperty(g, k, { value: v, writable: true, configurable: true, enumerable: false });
  def("console", console);
  def("localStorage", localStorage);
  def("sessionStorage", sessionStorage);
  def("fetch", fetch);
  def("process", process);
  def("window", { localStorage, sessionStorage });
  for (const k of ["setTimeout", "setInterval", "clearTimeout", "clearInterval", "requestAnimationFrame", "queueMicrotask"])
    if (k in g && k !== "queueMicrotask") delete g[k];

  // ---------------- rt: what Rust calls ----------------
  return {
    View,
    CxProto,
    fs,
    construct(Class, props, copy) {
      if (typeof Class !== "function") throw new TypeError("main.js must default-export a class extending View");
      const v = new Class(props);
      viewCopy.set(v, copy);
      return v;
    },
    init(view, props, copy) {
      if (typeof view.init === "function") settle(view.init(props, makeAsync(copy, null)));
    },
    render(view, copy) {
      if (typeof view.render !== "function") throw new TypeError("view has no render()");
      return view.render(makeSync(copy, host.call()));
    },
    close(view, copy) {
      if (typeof view.close === "function") return view.close(makeAsync(copy, null));
      return undefined;
    },
    call(fn, self, args, copy) {
      return fn.apply(self, [...args, makeSync(copy, host.call())]);
    },
    makeSync(copy) {
      return makeSync(copy, host.call());
    },
    makeAsync(copy) {
      return makeAsync(copy, null);
    },
    fire(id) {
      const f = timerCbs.get(id);
      if (!f) return false;
      try {
        f();
      } catch (e) {
        host.report(e);
      }
      return timerCbs.has(id);
    },
    forget(ids) {
      for (const id of ids) timerCbs.delete(id);
    },
    fetchDone(id, ok, payload) {
      const p = fetches.get(id);
      if (!p) return;
      fetches.delete(id);
      if (ok) p.res(response(payload));
      else p.rej(new TypeError(payload));
    },
  };
});
