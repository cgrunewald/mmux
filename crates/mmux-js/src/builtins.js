// Builtins mmux replaces in every JS realm (mmux-js, herdr), docs/fuzzing.md findings F3 / F7.
//
// Array / TypedArray sort in JS (F3). Boa 0.22 sorts with Rust's `slice::sort_by`,
// which panics when the comparator is not a total order: `a.sort(() => Math.random() - 0.5)` (the usual shuffle
// idiom) or a `toString` that returns random strings took down the whole JS thread. This is a stable bottom-up
// merge sort with the spec's SortCompare (undefined last, holes removed, NaN as 0, ToString order without a
// comparator); any comparator result is fine. Loops here count against the engine's loop-iteration limit.
//
// Also `Array.prototype.join` (and so `toString` / `String(array)`): Boa's native join reserves memory for the
// whole length up front (`a.length = 2**32 - 1; String(a)` asked for 64 GiB and aborted) and recurses natively
// into nested arrays (a 10^4-deep `[[[…]]]` overflowed the stack). This one walks the array in JS, so the CPU
// budget, the loop limit and the recursion limit apply; chunks of strings go to the native join. Cyclic arrays
// join as "" like Boa's (and V8's).
(function () {
  "use strict";
  const mk = (name, len, f) => {
    Object.defineProperty(f, "name", { value: name });
    Object.defineProperty(f, "length", { value: len });
    return f;
  };
  const checkFn = (comparefn) => {
    if (comparefn !== undefined && typeof comparefn !== "function") {
      throw new TypeError("The comparison function must be either a function or undefined");
    }
  };
  const toLength = (v) => {
    const n = Math.trunc(Number(v));
    if (!(n > 0)) return 0;
    return Math.min(n, Number.MAX_SAFE_INTEGER);
  };
  // stable merge sort of `items` (an ordinary array) with `cmp(x, y)` → number
  const mergeSort = (items, cmp) => {
    const n = items.length;
    let a = items;
    let b = new Array(n);
    for (let w = 1; w < n; w *= 2) {
      for (let lo = 0; lo < n; lo += 2 * w) {
        const mid = Math.min(lo + w, n);
        const hi = Math.min(lo + 2 * w, n);
        let i = lo;
        let j = mid;
        let k = lo;
        while (i < mid && j < hi) {
          b[k++] = cmp(a[j], a[i]) < 0 ? a[j++] : a[i++];
        }
        while (i < mid) b[k++] = a[i++];
        while (j < hi) b[k++] = a[j++];
      }
      const t = a;
      a = b;
      b = t;
    }
    return a;
  };
  const arrayCompare = (comparefn) => (x, y) => {
    if (x === undefined) return y === undefined ? 0 : 1;
    if (y === undefined) return -1;
    if (comparefn !== undefined) {
      const v = Number(comparefn(x, y));
      return v !== v ? 0 : v;
    }
    const xs = String(x);
    const ys = String(y);
    return xs < ys ? -1 : xs > ys ? 1 : 0;
  };
  const typedCompare = (comparefn) => (x, y) => {
    if (comparefn !== undefined) {
      const v = Number(comparefn(x, y));
      return v !== v ? 0 : v;
    }
    if (x !== x) return y !== y ? 0 : 1;
    if (y !== y) return -1;
    if (x < y) return -1;
    if (x > y) return 1;
    if (x === 0 && y === 0) {
      const nx = Object.is(x, -0);
      const ny = Object.is(y, -0);
      return nx && !ny ? -1 : !nx && ny ? 1 : 0;
    }
    return 0;
  };
  // the elements of array-like `obj` (holes skipped when `skipHoles`)
  const collect = (obj, len, skipHoles) => {
    const items = [];
    for (let k = 0; k < len; k++) {
      if (!skipHoles || k in obj) items.push(obj[k]);
    }
    return items;
  };
  const define = (proto, name, f) =>
    Object.defineProperty(proto, name, { value: f, writable: true, enumerable: false, configurable: true });

  define(Array.prototype, "sort", mk("sort", 1, function (comparefn) {
    checkFn(comparefn);
    const obj = Object(this);
    const len = toLength(obj.length);
    const sorted = mergeSort(collect(obj, len, true), arrayCompare(comparefn));
    let i = 0;
    for (; i < sorted.length; i++) obj[i] = sorted[i];
    for (; i < len; i++) {
      if (i in obj && !delete obj[i]) throw new TypeError(`Cannot delete property ${i}`);
    }
    return obj;
  }));
  define(Array.prototype, "toSorted", mk("toSorted", 1, function (comparefn) {
    checkFn(comparefn);
    const obj = Object(this);
    const len = toLength(obj.length);
    if (len > 4294967295) throw new RangeError("Invalid array length");
    return mergeSort(collect(obj, len, false), arrayCompare(comparefn));
  }));
  // String repeat / padStart / padEnd: Boa builds the result through ~24 bytes per char (a 2^28-char `repeat`
  // asked for 6 GiB and aborted). Results over 2^25 chars (32 Mi) are refused like an engine's string limit.
  const MAX_CHARS = 33554432;
  const tooLong = () => new RangeError("Invalid string length");
  const thisString = (v, name) => {
    if (v === undefined || v === null) throw new TypeError(`String.prototype.${name} called on null or undefined`);
    return `${v}`;
  };
  const nativeRepeat = String.prototype.repeat;
  define(String.prototype, "repeat", mk("repeat", 1, function (count) {
    const s = thisString(this, "repeat");
    const n = Math.trunc(Number(count)) || 0;
    if (s.length > 0 && n > 0 && s.length * n > MAX_CHARS) throw tooLong();
    return nativeRepeat.call(s, n === Infinity ? count : n);
  }));
  for (const name of ["padStart", "padEnd"]) {
    const native = String.prototype[name];
    define(String.prototype, name, mk(name, 1, function (maxLength, fillString) {
      const s = thisString(this, name);
      const len = toLength(maxLength);
      if (len > MAX_CHARS && len > s.length && fillString !== "") throw tooLong();
      return native.call(s, len, fillString);
    }));
  }

  const nativeJoin = Array.prototype.join;
  const joining = [];
  define(Array.prototype, "join", mk("join", 1, function (separator) {
    const obj = Object(this);
    const len = toLength(obj.length);
    const sep = separator === undefined ? "," : `${separator}`;
    // the separators alone would be over 1 GiB of text: refuse before walking 2^32 holes
    if (len > 1 && sep.length * (len - 1) > 1073741824) throw new RangeError("Invalid string length");
    if (joining.includes(obj)) return "";
    joining.push(obj);
    try {
      const out = [];
      let chunk = [];
      for (let k = 0; k < len; k++) {
        const e = obj[k];
        chunk.push(e === undefined || e === null ? "" : `${e}`);
        if (chunk.length === 4096) {
          out.push(nativeJoin.call(chunk, sep));
          chunk = [];
        }
      }
      if (chunk.length > 0 || out.length === 0) out.push(nativeJoin.call(chunk, sep));
      return nativeJoin.call(out, sep);
    } finally {
      joining.pop();
    }
  }));
  const TA = Object.getPrototypeOf(Uint8Array.prototype);
  define(TA, "sort", mk("sort", 1, function (comparefn) {
    checkFn(comparefn);
    const len = this.length; // throws for a non-typed-array `this`
    const sorted = mergeSort(collect(this, len, false), typedCompare(comparefn));
    for (let i = 0; i < sorted.length && i < this.length; i++) this[i] = sorted[i];
    return this;
  }));
  define(TA, "toSorted", mk("toSorted", 1, function (comparefn) {
    checkFn(comparefn);
    const len = this.length;
    const out = new this.constructor(len);
    const sorted = mergeSort(collect(this, len, false), typedCompare(comparefn));
    for (let i = 0; i < len; i++) out[i] = sorted[i];
    return out;
  }));
})();
