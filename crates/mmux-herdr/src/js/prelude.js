// mmux herdr runtime prelude. Evaluated once per realm as a script; receives the private `host` object and
// returns the `rt` object the Rust side drives. Installs globals: console, localStorage, sessionStorage, window,
// process, fetch. Deliberately does NOT define setTimeout / setInterval / requestAnimationFrame (herdr has none).
(function (host) {
  "use strict";

  const CX = Symbol("mmux.cx");
  const timerCbs = new Map(); // timer id -> () => void
  const fetches = new Map(); // fetch id -> { res, rej }
  const viewCopy = new WeakMap(); // View instance -> copy id
  // Mods run in realms of their own (js/realms.rs): `instanceof` a host constructor is false for their values,
  // so built-in types are told apart by their brand.
  const objToString = Object.prototype.toString;
  const tag = (v) => objToString.call(v).slice(8, -1);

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
    // GK:375 `cx.new(Class, props)`: a retained nested view. It lives inside the copy that made it (its timers,
    // tasks and `cx.notify()` belong to that copy, so a notify re-renders the copy and with it the child) and
    // renders wherever it is a child (`.child(entity)`), once per render.
    new(Class, props) {
      const s = check(this);
      if (host.in_render()) throw new Error("cx.new() during render: create nested views in init, an event handler or a task");
      if (typeof Class !== "function") throw new TypeError("cx.new(Class, props): Class must be a View class");
      return makeEntity(Class, props === undefined ? {} : props, s.owner);
    },
  };

  // ---------------- nested views (cx.new) ----------------
  // A cx whose timers and tasks are remembered, so releasing the entity stops them.
  function trackingCx(cx, tasks) {
    const t = Object.create(cx);
    const keep = (task) => (tasks.push(task), task);
    Object.defineProperty(t, "timer", {
      get() {
        const tm = cx.timer;
        return { after: (...a) => keep(tm.after(...a)), every: (...a) => keep(tm.every(...a)) };
      },
    });
    Object.defineProperty(t, "spawn", { value: (body, opts) => keep(cx.spawn(body, opts)) });
    return t;
  }
  function makeEntity(Class, props, owner) {
    const view = new Class(props);
    viewCopy.set(view, owner);
    const tasks = [];
    let released = false;
    let mounted = -1;
    if (typeof view.init === "function") settle(view.init(props, trackingCx(makeAsync(owner, null), tasks)));
    const live = (what) => {
      if (released) throw new Error(`entity.${what}: the nested view was released`);
    };
    const entity = {
      set_props(next) {
        live("set_props()");
        if (host.in_render()) throw new Error("entity.set_props() during render");
        const p = next === undefined ? {} : next;
        if (typeof view.update === "function") settle(view.update(p, trackingCx(makeAsync(owner, null), tasks)));
        host.notify(owner);
      },
      release() {
        if (released) return false;
        released = true;
        for (const t of tasks) t.cancel();
        if (typeof view.close === "function") settle(view.close(makeAsync(owner, null)));
        host.notify(owner);
        return true;
      },
    };
    // Read by the kit when the entity is a child (kit/element.rs take_children).
    Object.defineProperty(entity, "__mmux_render", {
      value() {
        live("render");
        if (typeof view.render !== "function") throw new TypeError("a nested view has no render()");
        const call = host.call();
        if (mounted === call)
          throw new Error("an entity may be mounted once per render (it is already a child elsewhere in this one)");
        mounted = call;
        return view.render(makeSync(owner, call));
      },
    });
    return Object.freeze(entity);
  }

  // ---------------- console ----------------
  function fmt(v) {
    if (typeof v === "string") return v;
    if (tag(v) === "Error") return v.stack || String(v);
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
      if (tag(body) === "Uint8Array") body = String.fromCharCode(...body);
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
    writeFile(p, contents) {
      return wrap(() => host.fs_write(String(p), bytesArg(contents)));
    },
    mkdir(p, o) {
      return wrap(() => host.fs_mkdir(String(p), !!(o && o.recursive)));
    },
    unlink(p) {
      return wrap(() => host.fs_unlink(String(p)));
    },
    rmdir(p) {
      return wrap(() => host.fs_rmdir(String(p)));
    },
  };
  // A string stays a string (UTF-8 on the Rust side); bytes go over as a plain array.
  function bytesArg(v) {
    if (typeof v === "string") return v;
    if (tag(v) === "ArrayBuffer") return Array.from(new Uint8Array(v));
    if (ArrayBuffer.isView(v)) return Array.from(new Uint8Array(v.buffer, v.byteOffset, v.byteLength));
    if (v != null && typeof v.length === "number") return Array.from(v, (b) => Number(b) & 255);
    return String(v);
  }

  // ---------------- buffer (GK:22057) ----------------
  const B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  function utf8Bytes(str) {
    const out = [];
    for (const ch of str) {
      let c = ch.codePointAt(0);
      if (c < 0x80) out.push(c);
      else if (c < 0x800) out.push(0xc0 | (c >> 6), 0x80 | (c & 63));
      else if (c < 0x10000) out.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
      else out.push(0xf0 | (c >> 18), 0x80 | ((c >> 12) & 63), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
    }
    return out;
  }
  function utf8String(bytes) {
    let s = "";
    for (let i = 0; i < bytes.length; ) {
      const b = bytes[i];
      let c, n;
      if (b < 0x80) (c = b), (n = 1);
      else if (b >= 0xf0) (c = b & 7), (n = 4);
      else if (b >= 0xe0) (c = b & 15), (n = 3);
      else if (b >= 0xc0) (c = b & 31), (n = 2);
      else (c = 0xfffd), (n = 1);
      for (let k = 1; k < n; k++) {
        const x = bytes[i + k];
        if (x === undefined || (x & 0xc0) !== 0x80) {
          c = 0xfffd;
          n = k;
          break;
        }
        c = (c << 6) | (x & 63);
      }
      s += String.fromCodePoint(c > 0x10ffff ? 0xfffd : c);
      i += n;
    }
    return s;
  }
  function b64Bytes(str) {
    const clean = String(str).replace(/[^A-Za-z0-9+/\-_]/g, "").replace(/-/g, "+").replace(/_/g, "/");
    const out = [];
    let acc = 0, bits = 0;
    for (const ch of clean) {
      acc = (acc << 6) | B64.indexOf(ch);
      bits += 6;
      if (bits >= 8) {
        bits -= 8;
        out.push((acc >> bits) & 255);
      }
    }
    return out;
  }
  function b64String(bytes) {
    let s = "";
    for (let i = 0; i < bytes.length; i += 3) {
      const [a, b, c] = [bytes[i], bytes[i + 1], bytes[i + 2]];
      s += B64[a >> 2] + B64[((a & 3) << 4) | ((b ?? 0) >> 4)];
      s += b === undefined ? "=" : B64[((b & 15) << 2) | ((c ?? 0) >> 6)];
      s += c === undefined ? "=" : B64[c & 63];
    }
    return s;
  }
  const hexString = (bytes) => Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
  function hexBytes(str) {
    const out = [];
    for (let i = 0; i + 1 < str.length; i += 2) {
      const b = parseInt(str.slice(i, i + 2), 16);
      if (Number.isNaN(b)) break;
      out.push(b);
    }
    return out;
  }
  function encodingOf(e) {
    const n = String(e ?? "utf8").toLowerCase();
    if (n === "utf-8") return "utf8";
    if (n === "base64url") return "base64";
    if (n === "binary") return "latin1";
    if (["utf8", "base64", "hex", "latin1", "ascii"].includes(n)) return n;
    throw new TypeError(`Unknown encoding: ${e}`);
  }
  class Buffer extends Uint8Array {
    static from(value, encoding) {
      if (typeof value === "string") {
        const enc = encodingOf(encoding);
        const bytes =
          enc === "base64" ? b64Bytes(value)
          : enc === "hex" ? hexBytes(value)
          : enc === "latin1" || enc === "ascii" ? Array.from(value, (c) => c.charCodeAt(0) & 255)
          : utf8Bytes(value);
        return new Buffer(bytes);
      }
      if (tag(value) === "ArrayBuffer") return new Buffer(new Uint8Array(value));
      if (ArrayBuffer.isView(value)) return new Buffer(new Uint8Array(value.buffer, value.byteOffset, value.byteLength));
      if (value != null && typeof value.length === "number") return new Buffer(Array.from(value, (b) => Number(b) & 255));
      throw new TypeError("Buffer.from: expected a string, an ArrayBuffer or an array-like of bytes");
    }
    static alloc(size) {
      return new Buffer(Number(size) || 0);
    }
    static isBuffer(v) {
      return v instanceof Buffer;
    }
    toString(encoding) {
      const enc = encodingOf(encoding);
      if (enc === "base64") return b64String(this);
      if (enc === "hex") return hexString(this);
      if (enc === "latin1" || enc === "ascii") return Array.from(this, (b) => String.fromCharCode(b)).join("");
      return utf8String(this);
    }
  }
  const buffer = Object.freeze({ Buffer });

  // ---------------- crypto (GK:22076) ----------------
  function createHash(algorithm) {
    const alg = String(algorithm);
    const parts = [];
    const hash = {
      update(data) {
        for (const b of typeof data === "string" ? utf8Bytes(data) : bytesArg(data)) parts.push(b);
        return hash;
      },
      digest(encoding) {
        const out = Buffer.from(host.hash(alg, parts));
        return encoding === undefined ? out : out.toString(encoding);
      },
    };
    host.hash(alg, []); // an unknown algorithm throws here, as node's does
    return hash;
  }
  const randomBytes = (size) => Buffer.from(host.random(size));
  function randomUUID() {
    const b = host.random(16);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    const h = hexString(b);
    return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
  }
  const webcrypto = Object.freeze({
    getRandomValues(arr) {
      if (!ArrayBuffer.isView(arr) || tag(arr) === "Float32Array" || tag(arr) === "Float64Array")
        throw new TypeError("getRandomValues: expected an integer typed array");
      const bytes = host.random(arr.byteLength);
      new Uint8Array(arr.buffer, arr.byteOffset, arr.byteLength).set(bytes);
      return arr;
    },
    randomUUID,
  });
  const crypto = Object.freeze({ createHash, randomBytes, randomUUID, webcrypto });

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
    buffer,
    crypto,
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
