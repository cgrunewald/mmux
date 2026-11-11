# Boa patches

`boa_ast`, `boa_engine` and `boa_gc` are vendored. Everything else (`boa_parser`, `boa_interner`, `boa_macros`,
`boa_string`) still comes from crates.io 0.22.0. Wired in the root `Cargo.toml` (and `fuzz/Cargo.toml`):

```toml
[patch.crates-io]
boa_ast = { path = "third_party/boa/boa_ast" }
boa_engine = { path = "third_party/boa/boa_engine" }
boa_gc = { path = "third_party/boa/boa_gc" }
```

`third_party/boa/boa_engine/` = the crates.io `boa_engine-0.22.0` package unchanged (minus `.cargo_vcs_info.json`,
`.cargo-ok`, `Cargo.lock`) + the same `LICENSE-*` files, plus patches §2–§5 (commit `vendor boa_engine 0.22.0
unchanged` holds the pristine copy: `git diff <that commit> -- third_party/boa/boa_engine` is the whole patch,
~240 added lines in 11 files, every changed line marked `// mmux patch`; `vm/interrupt.rs` is new).

`third_party/boa/boa_ast/` = the crates.io `boa_ast-0.22.0` package unchanged (minus `.cargo_vcs_info.json`,
`.cargo-ok` and its own `Cargo.lock`), plus `LICENSE-MIT` / `LICENSE-UNLICENSE` from boa-dev/boa tag `v0.22`,
plus the patch below. Every changed line is marked `// mmux patch`.

## 1. `this` in an arrow function nested in another arrow function

**Symptom.** `({s:1, r(){ return (i => () => this.s)(0) }}).r()()` gives `undefined` (should be `1`). In module
(strict) code `this.x()` throws. One arrow level works. herdr mods do `rows.map(r => div().on_click(() => this.x()))`.

**Root cause.** The scope analyzer (`scope_analyzer.rs`, `visit_this_mut`) handles `this` inside an arrow by calling
`Scope::escape_this_in_enclosing_function_scope`. That walks out of the arrow and marks the *first* function scope
it meets as "this escaped". For a nested arrow that is the outer arrow, not the method. `optimize_scope_indices`
only reads `escaped_this()` for non-arrow functions (arrows never get a function environment for `this`), so the
method's `requires_function_scope` stays false, the method keeps no function environment, and at run time the
inner arrow's `this` lookup finds nothing and yields `undefined`.

**Fix (27 added / 3 removed lines, 2 files).** Scopes know whether they belong to an arrow (`Inner.arrow`,
`Scope::new_arrow`, created in `visit_function_like` when `arrow`), and the escape walk skips arrow scopes, so
`this` escapes into the nearest non-arrow function (method, plain function, class field/static block, module or
global). Same approach as the open upstream PR boa-dev/boa#5691.

**Upstream status (checked 2026-12-04).** Not fixed on `main` (2d8a534, 2026-11-24): `escape_this_in_enclosing_function_scope`
is unchanged. boa-dev/boa#5691 ("fix(ast): give nested arrow functions the `this` of their enclosing function",
opened 2026-11-24) is open and unmerged. Drop this vendored crate once a released Boa includes it.

**Proof.**
- `cargo test -p mmux-herdr --test js_semantics`: 3/3 pass patched; all 3 fail with the `[patch]` line removed.
- Boa's own tests against the patched crate: `boa_engine` 0.22.0 `cargo test --lib` 1114 passed; `boa_ast` tests 38 + 8 passed.

**Diff:**

```diff
--- a/boa_ast/src/scope.rs
+++ b/boa_ast/src/scope.rs
@@ -103,6 +103,8 @@
     index: Cell<u32>,
     bindings: RefCell<Vec<Binding>>,
     function: bool,
+    // mmux patch: an arrow function's scope; it has no `this` of its own.
+    arrow: bool,
     // Has the `this` been accessed/escaped outside the function environment boundary.
     this_escaped: Cell<bool>,
 
@@ -120,6 +122,7 @@
                 index: Cell::default(),
                 bindings: RefCell::default(),
                 function: true,
+                arrow: false, // mmux patch
                 this_escaped: Cell::new(false),
                 context: Rc::default(),
             }),
@@ -129,12 +132,24 @@
     /// Creates a new scope.
     #[must_use]
     pub fn new(parent: Self, function: bool) -> Self {
+        Self::with_kind(parent, function, false)
+    }
+
+    /// mmux patch: creates the function scope of an arrow function.
+    #[must_use]
+    pub fn new_arrow(parent: Self) -> Self {
+        Self::with_kind(parent, true, true)
+    }
+
+    // mmux patch: `new` body, plus the `arrow` flag.
+    fn with_kind(parent: Self, function: bool, arrow: bool) -> Self {
         Self {
             inner: Rc::new(Inner {
                 unique_id: parent.inner.context.next_unique_id(),
                 index: Cell::new(parent.inner.index.get() + 1),
                 bindings: RefCell::default(),
                 function,
+                arrow,
                 this_escaped: Cell::new(false),
                 context: parent.inner.context.clone(),
                 outer: Some(parent),
@@ -361,7 +376,10 @@
         let mut crossed_function_border = false;
 
         loop {
-            if crossed_function_border && current.is_function() {
+            // mmux patch: skip arrow function scopes, which take `this` from the function around them.
+            // Without this, `this` in an arrow nested in an arrow escapes only into the outer arrow, the
+            // method never keeps a function environment for it, and the inner arrow reads `undefined`.
+            if crossed_function_border && current.is_function() && !current.inner.arrow {
                 current.inner.this_escaped.set(true);
                 return;
             }
--- a/boa_ast/src/scope_analyzer.rs
+++ b/boa_ast/src/scope_analyzer.rs
@@ -1188,9 +1188,15 @@
             let name = name.to_js_string(self.interner);
             scope.create_immutable_binding(name, strict);
             *name_scope = Some(scope.clone());
-            Scope::new(scope, true)
+            scope
         } else {
-            Scope::new(self.scope.clone(), true)
+            self.scope.clone()
+        };
+        // mmux patch: mark arrow function scopes (see `Scope::escape_this_in_enclosing_function_scope`).
+        let function_scope = if arrow {
+            Scope::new_arrow(function_scope)
+        } else {
+            Scope::new(function_scope, true)
         };
 
         let function_scopes = function_declaration_instantiation(
```

## 2. boa_engine: host interrupt (CPU budget, cancel, heap cap reach builtin callbacks)

**Symptom.** `[...Array(1e4)].map(() => { for (let i = 0; i < 9e6; i++); })` runs ~15 min in mmux-js; Esc does
nothing; every later key binding gets `busy`. Same for `sort` comparators, `.call` / `.apply`, getters / setters,
promise jobs, a JSON reviver, `replace(re, fn)`; a herdr mod doing it in `render` hangs the UI thread.

**Root cause.** Boa 0.22 offers only `Script::evaluate_async_with_budget` (yields from the *top-level* run loop)
and a per-frame loop-iteration limit. JS a native builtin calls runs in a nested `Context::run()` that never
yields, so the host gets control back only when the whole builtin returns. No hook exists to stop it.

**Patch.** `vm/interrupt.rs` (new): `Context::set_interrupt(flag: Arc<AtomicBool>, every, poll)`,
`clear_interrupt`, `check_interrupt`. The VM reads the flag (one relaxed load + a countdown) at every loop back
edge (`IncrementLoopIteration`), every JS function call / construct (`function_call`, `function_construct`) and
every step of builtin loops over a JS-controlled length (`Array.prototype.*`, JSON parse/stringify walks,
`CreateListFromArrayLike`, `padStart`; in `JSON.stringify` also after each property, on the way back up: 43
check lines); every `every` points it calls the host's
poll. Flag set / poll true → `RuntimeLimitError::Interrupted` (new variant), an engine error: **not catchable**
(`try` / `catch` / `finally` do not run), it unwinds to the host. The poll also gets one call with
`flagged = true` before stopping, so a heap-cap flag can be re-checked after a forced GC. The flag may be set from any thread (mmux: a watchdog thread when the CPU deadline passes, Esc,
the heap meter), so a stop is noticed at the very next check point even when single steps are slow. Native-only paths that
Boa treats as infallible (`.expect` on internal methods of ordinary objects) are *not* interrupt points, so the
patch adds no panic path.

**Upstream status (checked 2026-12-10).** Requested in boa-dev/boa#3442 ("Cancel/Interrupt active evaluation",
open). Two open PRs: boa-dev/boa#5650 ("stop running code through an interrupt flag") and #5642
(`HostHooks::check_interrupt` + cumulative loop limit). #5475 (`Arc<AtomicBool>` flag) and #5380
(`HostHooks::on_tick`) were closed unmerged. Drop this section when a release ships one of them (map
`set_interrupt` onto it; mmux only needs: flag + periodic host poll + uncatchable).

## 3. boa_engine: native stack guard

**Symptom.** `flat(Infinity)` of a 10⁶-deep array, a 10⁶-long Proxy chain (`p.x`, `'x' in p`,
`Object.keys(p)`), a 10⁶-long prototype chain, the native `JSON.stringify` of a 10⁶-deep object: **stack
overflow, process abort** (the mmux-js thread has 64 MiB, herdr 16 MiB).

**Root cause.** These recurse through Rust (`[[Get]]` → target `[[Get]]`, `FlattenIntoArray`, `SerializeJSON*`)
without pushing VM frames, so the 512-frame recursion limit never sees them.

**Patch.** `Context::set_native_stack_floor(Option<usize>)`: the lowest stack address the engine may use. Checked
(an address compare) in the object internal-method dispatchers (`__get__`, `__set__`, `__has_property__`,
`__get_own_property__`, `__define_own_property__`, `__delete__`, `__own_property_keys__`, `__get/set_prototype_of__`,
`__try_get__`) and in `check_runtime_limits` (every call): below the floor → catchable
`RangeError: Maximum call stack size exceeded` (V8's wording). It only fails where the stack would otherwise
overflow. mmux sets the floor to the thread's stack bottom + ¼ of its size (`mmux_js::limits::stack_floor`,
pthread stack bounds), whatever thread runs the context.

**Upstream status.** No issue or PR found for native-recursion overflow in proxies / `flat` (searched
2026-12-10). Draft below if needed.

## 4. boa_engine: no up-front reservation for JS-controlled lengths

**Symptom.** `a.length = 2**32-1; JSON.stringify(a)` reserves 96 GiB, `join` 64 GiB, `sort` 32 GiB,
`f.apply(null, {length: 2**32-1})` 64 GiB, `'x'.repeat(2**28)` 6 GiB, `padStart(2**32-1)` 8 GiB, before any limit
check: allocation failure **aborts** (Linux), or a multi-hour walk (macOS overcommit).

**Patch.** Those `Vec::with_capacity(len)` start at `min(len, 1024)` (padStart: 64 Ki) and grow; the walks are
interrupt check points (§2), so the budget / heap cap stop them. 7 lines.

**Upstream status.** boa-dev/boa#5621 ("Unbounded allocation from JS-controlled lengths aborts the process",
open, 2026-10-31) lists the same sites; no PR yet.

**Proof (§2–§4).** Each mmux regression test fails without the patch (the interrupt not installed, the
reservations restored): see the PR "failing before" table; `cargo test -p mmux-js -p mmux-herdr` pass with it.

## 5. boa_engine: prototype transitions pruned in amortized O(1)

**Symptom.** `let o = {}; for (let i = 0; i < 1e6; i++) o = Object.create(o)` (or `{__proto__: o}`,
`Object.setPrototypeOf`) is quadratic: 10⁵ 0.1 s, 4·10⁵ 1.5 s, 10⁶ ~10 s of CPU in a debug build (plain
`Context`, no mmux limits). `mmux-js::misbehaving::native_recursion_is_a_range_error` builds such a chain and
ran past its 20 s ceiling on the Linux CI runner.

**Root cause.** Each new prototype adds a transition to the root shape (`ForwardTransition::insert_prototype`:
a map prototype → weak shape). Every 256 insertions the map is pruned of collected shapes by walking all of
it. In a chain every entry stays alive, so each prune walks n live entries for nothing: n²/512 steps.

**Patch (`object/shape/shared_shape/forward_transition.rs`, ~20 lines).** `TransitionMap` remembers how many
entries survived the last prune; the 256-insertion prune runs only once the map has at least doubled since
(same for property transitions; the explicit prune when a lookup finds a dead entry is unchanged). Garbage is
still pruned every 256 insertions while few entries are alive (Boa's own `test_prune_*_on_counter_limit` tests
are unchanged and pass); a map of live entries is walked once per doubling.

**Upstream status.** No issue or PR found (searched 2026-12-11); `main` still prunes on the counter alone.

**Proof.** `mmux-js` `limits::tests::prototype_chain_builds_in_linear_time` (4× the chain: < 8× the CPU) fails
with the original file (10⁵ 0.10 s, 4·10⁵ 1.44 s) and passes with the patch.

## 6. boa_gc: no realloc of the collector's lists after every collection

`third_party/boa/boa_gc/` = the crates.io `boa_gc-0.22.0` package unchanged (minus `.cargo_vcs_info.json`,
`.cargo-ok`, `Cargo.lock`) + the `LICENSE-*` files (commit `vendor boa_gc 0.22.0 unchanged` holds the pristine
copy), plus this patch (`src/lib.rs`, every changed line marked `// mmux patch`).

**Symptom.** Under the mmux heap cap (`[js] memory_mb`), a run whose heap is near the cap stops making progress:
`const m = new Map(); for (let i = 0; ; i++) m.set(i, {i})` with a 16 MiB cap never reaches "out of memory"
(one forced collection per loop iteration: `mmux-js::misbehaving::heap_cap_stops_runaway_allocation`, "hung",
macOS and Linux); a 10⁶-long prototype chain under 256 MiB ran for minutes (`native_recursion_is_a_range_error`,
Linux CI). Without mmux: every collection costs an extra O(n) copy.

**Root cause.** `Collector::collect` ends with `gc.strongs.shrink_to(gc.strongs.len() >> 2)` (same for `weaks`,
`weak_maps`). `shrink_to` keeps at least the length, so each list is shrunk to exactly its length after every
collection, and the next GC allocation reallocates it to twice that: len × 8 bytes at once (10 MiB for 1.3·10⁶
objects). mmux's heap meter (`mmux_js::heap`) sees that growth right after its forced collection brought the run
under the cap, crosses the cap again, forces another collection (which shrinks the list again), and so on.

**Patch (~15 lines).** A list is shrunk (to twice its length) only when it is at most a quarter full. mmux also
spaces its own forced collections (`Meter::rearm`, crates/mmux-js/src/heap.rs).

**Upstream status.** `main` still has the `shrink_to(len >> 2)` lines (checked 2026-12-11); no issue found.

**Proof.** `heap_cap_stops_runaway_allocation` ("Map growth": hung past 20 s) and
`limits::tests::live_heap_near_the_cap_does_not_collect_at_every_check_point` pass with it; Boa's own
`boa_engine` lib tests (1114) pass against the patched crates.

## Draft upstream issue (not submitted)

> Only needed if boa-dev/boa#5691 stalls; otherwise comment on that PR with the extra cases below.

**Title:** `this` is `undefined` in an arrow function nested inside another arrow function

**Body:**

`this` inside an arrow function that is itself nested in an arrow function does not resolve to the enclosing
method's `this`. A single level of arrow works.

```js
const o = { s: 1, r() { return (i => () => this.s)(0); } };
o.r()();                                                    // undefined, expected 1
({ s: 1, r() { return [0].map(a => [0].map(b => this.s)); } }).r()[0][0]; // undefined, expected 1
(function () { return (() => () => this.s)()(); }).call({ s: 1 });          // undefined, expected 1
```

Also reproduced in class methods and async methods (before and after `await`). In strict/module code `this.s`
throws a TypeError instead. `arguments` and `new.target` in the same position are correct.

Boa version: 0.22.0 (also reproduces on `main` at 2d8a534).

Cause: `Scope::escape_this_in_enclosing_function_scope` (core/ast/src/scope.rs) marks `this_escaped` on the first
enclosing function scope, which for a nested arrow is the outer arrow. `optimize_scope_indices` ignores
`escaped_this()` for arrows, so the method never gets a function environment holding `this`. Skipping arrow
scopes in that walk fixes it (this is what #5691 does).
