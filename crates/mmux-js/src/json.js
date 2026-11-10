// JSON.stringify in JS (docs/fuzzing.md, finding F9), installed in mmux-js contexts (key bindings, `mmux js`,
// hook JS) only: ~7x slower than the native one on large values, too slow for herdr mods' render loops.
(function () {
  "use strict";
  const mk = (name, len, f) => {
    Object.defineProperty(f, "name", { value: name });
    Object.defineProperty(f, "length", { value: len });
    return f;
  };
  const define = (obj, name, f) =>
    Object.defineProperty(obj, name, { value: f, writable: true, enumerable: false, configurable: true });
  const toLength = (v) => {
    const n = Math.trunc(Number(v));
    if (!(n > 0)) return 0;
    return Math.min(n, Number.MAX_SAFE_INTEGER);
  };
  const nativeJoin = Array.prototype.join;
  // JSON.stringify in JS: Boa's native one reserves memory for a whole array length up front (a 2^32-1 sparse
  // array asked for 96 GiB and aborted) and recurses natively (a 10^5-deep object overflowed the stack). This
  // walks objects and arrays in JS (loop, recursion and budget limits apply) and hands only strings and numbers
  // to the native one. Spec SerializeJSONProperty: toJSON, replacer function / property list, boxed primitives,
  // gap, cycles → TypeError, BigInt → TypeError.
  const nativeStringify = JSON.stringify;
  const isArray = Array.isArray;
  const keysOf = Object.keys;
  const getProto = Object.getPrototypeOf;
  const objectProto = Object.prototype;
  const slot = (f, v) => {
    try {
      f.call(v);
      return true;
    } catch {
      return false;
    }
  };
  const numberValueOf = Number.prototype.valueOf;
  const stringValueOf = String.prototype.valueOf;
  const booleanValueOf = Boolean.prototype.valueOf;
  const bigintValueOf = BigInt.prototype.valueOf;
  define(JSON, "stringify", mk("stringify", 3, function (value, replacer, space) {
    let replacerFn;
    let propertyList;
    if (typeof replacer === "function") {
      replacerFn = replacer;
    } else if (isArray(replacer)) {
      const seen = new Set();
      const len = toLength(replacer.length);
      for (let k = 0; k < len; k++) {
        const v = replacer[k];
        let item;
        if (typeof v === "string") item = v;
        else if (typeof v === "number") item = `${v}`;
        else if (typeof v === "object" && v !== null && (slot(stringValueOf, v) || slot(numberValueOf, v))) item = `${v}`;
        if (item !== undefined) seen.add(item);
      }
      propertyList = [...seen];
    }
    if (typeof space === "object" && space !== null) {
      if (slot(numberValueOf, space)) space = Number(space);
      else if (slot(stringValueOf, space)) space = `${space}`;
    }
    let gap = "";
    if (typeof space === "number") {
      const n = Math.min(10, Math.trunc(space) || 0);
      gap = n >= 1 ? " ".repeat(n) : "";
    } else if (typeof space === "string") {
      gap = space.slice(0, 10);
    }
    const stack = [];
    const quoted = new Map(); // property name → `"name":`
    let indent = "";
    const property = (holder, key) => {
      let v = holder[key];
      if ((typeof v === "object" && v !== null) || typeof v === "bigint") {
        const toJSON = v.toJSON;
        if (typeof toJSON === "function") v = toJSON.call(v, key);
      }
      if (replacerFn !== undefined) v = replacerFn.call(holder, key, v);
      // plain objects and arrays (nearly every value) skip the boxed-primitive probes
      if (typeof v === "object" && v !== null && !isArray(v) && getProto(v) !== objectProto) {
        if (slot(numberValueOf, v)) v = Number(v);
        else if (slot(stringValueOf, v)) v = `${v}`;
        else if (slot(booleanValueOf, v)) v = booleanValueOf.call(v);
        else if (slot(bigintValueOf, v)) v = bigintValueOf.call(v);
      }
      if (v === null) return "null";
      switch (typeof v) {
        case "boolean":
          return v ? "true" : "false";
        case "string":
          return nativeStringify(v);
        case "number":
          return isFinite(v) ? `${v}` : "null";
        case "bigint":
          throw new TypeError("BigInt value can't be serialized in JSON");
        case "object":
          return isArray(v) ? array(v) : object(v);
        default:
          return undefined;
      }
    };
    const enter = (v) => {
      if (stack.includes(v)) throw new TypeError("cyclic object value");
      stack.push(v);
      const outer = indent;
      indent += gap;
      return outer;
    };
    const wrap = (open, close, parts, outer) => {
      if (parts.length === 0) return open + close;
      if (gap === "") return open + nativeJoin.call(parts, ",") + close;
      return `${open}\n${indent}${nativeJoin.call(parts, `,\n${indent}`)}\n${outer}${close}`;
    };
    const object = (v) => {
      const outer = enter(v);
      const parts = [];
      for (const p of propertyList ?? keysOf(v)) {
        const s = property(v, p);
        if (s !== undefined) {
          let q = quoted.get(p);
          if (q === undefined) {
            q = nativeStringify(p) + (gap === "" ? ":" : ": ");
            quoted.set(p, q);
          }
          parts.push(q + s);
        }
      }
      const out = wrap("{", "}", parts, outer);
      stack.pop();
      indent = outer;
      return out;
    };
    const array = (v) => {
      const outer = enter(v);
      const parts = [];
      const len = toLength(v.length);
      // ≥ 5 bytes per element ("null,"): over 2^27 elements is over 640 MiB of JSON, refuse before walking holes
      if (len > 134217728) throw new RangeError("Invalid string length");
      for (let k = 0; k < len; k++) parts.push(property(v, `${k}`) ?? "null");
      const out = wrap("[", "]", parts, outer);
      stack.pop();
      indent = outer;
      return out;
    };
    return property({ "": value }, "");
  }));
})();
