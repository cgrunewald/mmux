// mmux herdr host-realm lockdown (docs/fuzzing.md F11). Evaluated once, as a script, in the host realm before
// any mod code runs; returns { lockdown(roots), harden(value) }.
//
// Mods run in realms of their own (one per bundle, src/js/realms.rs), so a mod that patches its built-ins
// changes only its own. What every realm shares lives in the host realm: the prelude (View, Context
// prototype, console, storage, fetch, fs, buffer, crypto), the kit (element prototypes, builders) and the
// `herdr` module, plus whatever those return (arrays, plain objects, promises). `lockdown` freezes the host
// realm's intrinsics and global object and those shared objects, deeply: a mod can no longer reach a shared
// `Array.prototype.map`, `JSON`, `Function.prototype.apply` or `herdr.exec` and change it for everyone.
//
// The override mistake: in a frozen realm `obj.toString = f` (or `err.message = m` on an error without its own
// message) throws in strict code because the inherited property is read-only. A few such properties become
// accessors whose setter defines an own property on the receiver instead (SES's "enablements").
(function () {
  "use strict";
  const { freeze, getOwnPropertyDescriptor, getOwnPropertyDescriptors, getPrototypeOf, defineProperty, hasOwn } = Object;
  const ownKeys = Reflect.ownKeys;
  const seen = new WeakSet();

  const isObj = (v) => (typeof v === "object" && v !== null) || typeof v === "function";

  function harden(root) {
    const queue = [root];
    while (queue.length > 0) {
      const o = queue.pop();
      if (!isObj(o) || seen.has(o)) continue;
      seen.add(o);
      try {
        freeze(o);
      } catch {
        // a typed array with elements cannot be frozen; its prototype chain still is
      }
      const ds = getOwnPropertyDescriptors(o);
      for (const k of ownKeys(ds)) {
        const d = ds[k];
        if ("value" in d) queue.push(d.value);
        else {
          queue.push(d.get);
          queue.push(d.set);
        }
      }
      queue.push(getPrototypeOf(o));
    }
    return root;
  }

  function enable(obj, names) {
    for (const name of names) {
      const d = getOwnPropertyDescriptor(obj, name);
      if (!d || !("value" in d) || !d.configurable) continue;
      const value = d.value;
      defineProperty(obj, name, {
        get() {
          return value;
        },
        set(v) {
          if (this === obj || !isObj(this)) throw new TypeError(`Cannot assign to read only property '${name}'`);
          if (hasOwn(this, name)) this[name] = v;
          else defineProperty(this, name, { value: v, writable: true, enumerable: true, configurable: true });
        },
        enumerable: d.enumerable,
        configurable: false,
      });
    }
  }

  // Intrinsics not reachable from a global by property walk.
  function hidden() {
    const out = [];
    const tryPush = (f) => {
      try {
        out.push(f());
      } catch {
        // not supported by this engine build
      }
    };
    tryPush(() => getPrototypeOf(function* () {}));
    tryPush(() => getPrototypeOf(async function () {}));
    tryPush(() => getPrototypeOf(async function* () {}));
    tryPush(() => getPrototypeOf([][Symbol.iterator]()));
    tryPush(() => getPrototypeOf(new Map()[Symbol.iterator]()));
    tryPush(() => getPrototypeOf(new Set()[Symbol.iterator]()));
    tryPush(() => getPrototypeOf(""[Symbol.iterator]()));
    tryPush(() => getPrototypeOf("".matchAll(/a/g)));
    tryPush(() => getPrototypeOf(Int8Array));
    tryPush(() => getPrototypeOf([].values().map((x) => x)));
    tryPush(() => getPrototypeOf(Iterator.from({ next() { return { done: true }; } })));
    tryPush(() => getOwnPropertyDescriptor(Function.prototype, "caller").get);
    tryPush(() => getOwnPropertyDescriptor((function () { return arguments; })(), "callee").get);
    return out;
  }

  function lockdown(roots) {
    enable(Object.prototype, ["constructor", "toString", "valueOf", "toLocaleString"]);
    for (const E of [Error, EvalError, RangeError, ReferenceError, SyntaxError, TypeError, URIError, AggregateError])
      enable(E.prototype, ["constructor", "message", "name", "toString"]);
    enable(Function.prototype, ["constructor", "toString"]);
    for (const h of hidden()) harden(h);
    for (const r of roots) harden(r);
    harden(globalThis);
  }

  // A fresh mod realm's global (`target`) gets the globals the host added to its own (console, fetch, storage,
  // process, window): writable there, so a mod may wrap them for itself. `window` is a copy per realm.
  const loose = (d) =>
    "value" in d
      ? { value: d.value, writable: true, enumerable: d.enumerable, configurable: true }
      : { get: d.get, set: d.set, enumerable: d.enumerable, configurable: true };
  // `instanceof` across realms: a host array is not `instanceof` a mod realm's Array. The mod realm's
  // constructors also accept instances of their host twin (a subclass keeps the ordinary check).
  const ordinaryHasInstance = Function.prototype[Symbol.hasInstance];
  const BRIDGED = ["Object", "Array", "Function", "Error", "EvalError", "RangeError", "ReferenceError", "SyntaxError",
    "TypeError", "URIError", "AggregateError", "Promise", "Map", "Set", "WeakMap", "WeakSet", "Date", "RegExp",
    "ArrayBuffer", "DataView", "Int8Array", "Uint8Array", "Uint8ClampedArray", "Int16Array", "Uint16Array",
    "Int32Array", "Uint32Array", "Float32Array", "Float64Array", "BigInt64Array", "BigUint64Array"];
  function bridge(target) {
    for (const name of BRIDGED) {
      const C = target[name];
      const H = globalThis[name];
      if (typeof C !== "function" || typeof H !== "function" || C === H) continue;
      defineProperty(C, Symbol.hasInstance, {
        value: {
          [Symbol.hasInstance](v) {
            return ordinaryHasInstance.call(this, v) || (this === C && ordinaryHasInstance.call(H, v));
          },
        }[Symbol.hasInstance],
        writable: true,
        configurable: true,
      });
    }
  }

  function adopt(target) {
    bridge(target);
    for (const k of ownKeys(globalThis)) {
      if (hasOwn(target, k)) continue;
      const d = getOwnPropertyDescriptor(globalThis, k);
      if (k === "window" && isObj(d.value)) {
        const w = Object.create(target.Object.prototype);
        for (const wk of ownKeys(d.value)) defineProperty(w, wk, loose(getOwnPropertyDescriptor(d.value, wk)));
        defineProperty(target, k, loose({ value: w, enumerable: d.enumerable }));
      } else defineProperty(target, k, loose(d));
    }
  }

  return { lockdown, harden, adopt };
});
