# Boa patches

Only `boa_ast` is vendored. Everything else (`boa_engine`, `boa_gc`, `boa_parser`, `boa_interner`, `boa_macros`,
`boa_string`) still comes from crates.io 0.22.0. Wired in the root `Cargo.toml`:

```toml
[patch.crates-io]
boa_ast = { path = "third_party/boa/boa_ast" }
```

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
