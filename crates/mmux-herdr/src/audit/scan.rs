//! The static scanner: parses each JS file with Boa's parser (the same one the runtime uses, so a file that
//! scans is the file that runs) and lists every capability use.
//!
//! What counts (see [`super::Kind`]):
//! 1. Calls of `exec` / `hc` / `writeTextFile` imported from `"herdr"` (named, renamed, namespace or default
//!    import, `await import("herdr")`, destructuring), of the global `fetch` (also `globalThis.fetch`), and of
//!    anything from `child_process` / `fs` / `http` / `net` style modules (not available in mmux, flagged anyway).
//! 2. Aliases: `const e = exec`, `const { exec: e } = herdr`, `const h = herdr; h.exec(…)`, `e.call(…)`,
//!    `e.bind(…)`, and capabilities re-exported by another file of the bundle (`export { exec } from "herdr"`,
//!    `export const run = exec`). Aliases are tracked flow-insensitively (a shadowing local is reported too:
//!    over-reporting is safe, missing is not).
//! 3. Dynamic forms, reported as [`super::Kind::Dynamic`] ("review by hand"): a capability or the herdr
//!    namespace used as a value (passed, stored, returned), computed member access on it (`herdr[name]`,
//!    `globalThis[k]`), `eval`, `Function` / `new Function`, `x.constructor` (from a function: the Function
//!    constructor), a computed key that spells `constructor` / `__proto__` / `prototype` once constant-folded
//!    (`f["constr" + "uctor"]`, `` f[`con${"structor"}`] ``, `f[["con", "structor"].join("")]`, a `const` holding
//!    one: [`fold`]), any other computed key on a function or class value (`g[k]`), `{ constructor: C } = f`,
//!    `require`, `import()` of a non-literal, `with`, destructuring a namespace with a computed
//!    key / rest / nested pattern, and a file that does not parse or nests too deeply (`mmux_js::nesting`).
//!    Static analysis of JS is never complete: the runtime gate ([`super::gate`]) is what enforces approvals.
//!
//! `/re/.exec(s)` and other members named `exec` on non-herdr objects are not capability uses.

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use boa_engine::ast::declaration::{
    Binding, ExportDeclaration, ImportDeclaration, ImportKind, ReExportKind, Variable,
};
use boa_engine::ast::function::{
    AsyncFunctionDeclaration, AsyncGeneratorDeclaration, ClassDeclaration, FunctionDeclaration,
    GeneratorDeclaration,
};
use boa_engine::ast::expression::access::{PropertyAccess, PropertyAccessField};
use boa_engine::ast::expression::literal::{LiteralKind, PropertyDefinition, TemplateElement};
use boa_engine::ast::expression::operator::assign::{AssignOp, AssignTarget};
use boa_engine::ast::expression::operator::binary::{ArithmeticOp, BinaryOp};
use boa_engine::ast::expression::operator::Assign;
use boa_engine::ast::expression::{
    Call, Identifier, ImportCall, New, Optional, OptionalOperationKind, TaggedTemplate,
};
use boa_engine::ast::pattern::{ArrayPatternElement, ObjectPatternElement, Pattern};
use boa_engine::ast::property::PropertyName;
use boa_engine::ast::statement::With;
use boa_engine::ast::visitor::{VisitWith, Visitor};
use boa_engine::ast::{Expression, ModuleItem, Position, Span, Spanned};
use boa_engine::interner::{Interner, Sym};
use boa_engine::parser::{Parser, Source};

use super::{Finding, Kind};

/// Modules whose exports are capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ns {
    Herdr,
    Fs,
    ChildProcess,
    Net,
    /// `globalThis` / `self` / `global`.
    Global,
}

/// What a name (or expression) is bound to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Bind {
    /// A capability function: its kind and how to show it (`exec`, `herdr.exec`, `fetch`).
    Cap(Kind, String),
    /// A namespace whose members may be capabilities.
    Ns(Ns),
}

/// `module specifier` → the namespace it is, for the modules that matter.
pub fn native_ns(spec: &str) -> Option<Ns> {
    let s = spec.strip_prefix("node:").unwrap_or(spec);
    match s {
        "herdr" => Some(Ns::Herdr),
        "fs" | "fs/promises" => Some(Ns::Fs),
        "child_process" => Some(Ns::ChildProcess),
        "http" | "https" | "http2" | "net" | "tls" | "dgram" | "undici" => Some(Ns::Net),
        _ => None,
    }
}

const HERDR_CAPS: &[&str] = &["exec", "hc", "writeTextFile"];

const FS_WRITES: &[&str] = &[
    "writeFile",
    "writeFileSync",
    "appendFile",
    "appendFileSync",
    "unlink",
    "unlinkSync",
    "rm",
    "rmSync",
    "rmdir",
    "rmdirSync",
    "mkdir",
    "mkdirSync",
    "rename",
    "renameSync",
    "copyFile",
    "copyFileSync",
    "cp",
    "cpSync",
    "symlink",
    "symlinkSync",
    "chmod",
    "chmodSync",
    "truncate",
    "open",
    "openSync",
    "createWriteStream",
];

/// A member of a namespace: the capability it is, if any.
pub fn member(ns: Ns, name: &str) -> Option<Bind> {
    let cap = |k: Kind, prefix: &str| Some(Bind::Cap(k, format!("{prefix}.{name}")));
    match ns {
        Ns::Herdr => match name {
            "exec" => cap(Kind::Exec, "herdr"),
            "hc" => cap(Kind::Hc, "herdr"),
            "writeTextFile" => cap(Kind::FsWrite, "herdr"),
            "default" => Some(Bind::Ns(Ns::Herdr)),
            _ => None,
        },
        Ns::Fs => match name {
            "promises" | "default" => Some(Bind::Ns(Ns::Fs)),
            n if FS_WRITES.contains(&n) => cap(Kind::FsWrite, "fs"),
            _ => None,
        },
        Ns::ChildProcess => cap(Kind::Exec, "child_process"),
        Ns::Net => cap(Kind::Fetch, "net"),
        Ns::Global => match name {
            "fetch" => Some(Bind::Cap(Kind::Fetch, "globalThis.fetch".into())),
            "eval" | "Function" => Some(Bind::Cap(Kind::Dynamic, format!("globalThis.{name}"))),
            "globalThis" | "self" | "window" => Some(Bind::Ns(Ns::Global)),
            _ => None,
        },
    }
}

/// Global names a mod can reach without importing.
fn globals() -> HashMap<String, Bind> {
    let mut m = HashMap::new();
    m.insert("fetch".into(), Bind::Cap(Kind::Fetch, "fetch".into()));
    m.insert("eval".into(), Bind::Cap(Kind::Dynamic, "eval".into()));
    m.insert(
        "Function".into(),
        Bind::Cap(Kind::Dynamic, "Function".into()),
    );
    m.insert("require".into(), Bind::Cap(Kind::Dynamic, "require".into()));
    for g in ["globalThis", "self", "global"] {
        m.insert(g.into(), Bind::Ns(Ns::Global));
    }
    m
}

// ---------------------------------------------------------------------------------------------- files

type Parsed = (boa_engine::ast::Module, Interner);

/// One parsed file of a bundle.
pub struct Unit {
    /// Bundle-relative path (`mods/x/main.js`), `/`-separated.
    pub rel: String,
    src: String,
    line_starts: Vec<usize>,
    parsed: Result<Parsed, String>,
}

impl Unit {
    pub fn parse(rel: impl Into<String>, src: impl Into<String>) -> Unit {
        let rel = rel.into();
        let src = src.into();
        let mut interner = Interner::default();
        let scope = boa_engine::ast::scope::Scope::new_global();
        // too deep for the parser's native stack: reported like a file that does not parse (review by hand)
        let parsed = mmux_js::nesting::check(&src).and_then(|()| {
            Parser::new(Source::from_bytes(src.as_bytes()))
                .parse_module(&scope, &mut interner)
                .map(|m| (m, interner))
                .map_err(|e| e.to_string())
        });
        let mut line_starts = vec![0];
        line_starts.extend(src.match_indices('\n').map(|(i, _)| i + 1));
        Unit {
            rel,
            src,
            line_starts,
            parsed,
        }
    }

    /// Relative specifiers (`./x.js`, `../y.js`, `/abs`) this file imports or re-exports, as written.
    pub fn relative_imports(&self) -> Vec<String> {
        let Ok((m, i)) = &self.parsed else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for item in m.items().items() {
            let spec = match item {
                ModuleItem::ImportDeclaration(d) => Some(d.specifier().sym()),
                ModuleItem::ExportDeclaration(e) => match &**e {
                    ExportDeclaration::ReExport { specifier, .. } => Some(specifier.sym()),
                    _ => None,
                },
                _ => None,
            };
            if let Some(s) = spec.map(|s| i.resolve_expect(s).to_string()) {
                if is_relative(&s) {
                    out.push(s);
                }
            }
        }
        // literal `import("./x.js")`
        let mut c = ImportCollector { i, out: &mut out };
        let _ = m.visit_with(&mut c);
        out
    }

    /// Byte offset of a 1-based (line, column) position (columns count chars).
    fn offset(&self, p: Position) -> usize {
        let line = (p.line_number() as usize).saturating_sub(1);
        let Some(&start) = self.line_starts.get(line) else {
            return self.src.len();
        };
        let col = (p.column_number() as usize).saturating_sub(1);
        self.src[start..]
            .char_indices()
            .nth(col)
            .map(|(o, _)| start + o)
            .unwrap_or(self.src.len())
    }

    /// The source text of an expression (callee included), whitespace squeezed, at most `max` chars.
    fn expr_text(&self, e: &Expression, max: usize) -> String {
        self.text(full_span(e), max)
    }

    /// The source text of a span, whitespace squeezed, at most `max` chars.
    fn text(&self, s: Span, max: usize) -> String {
        let (a, b) = (self.offset(s.start()), self.offset(s.end()));
        let raw = self.src.get(a..b.max(a)).unwrap_or("");
        squeeze(raw, max)
    }
}

/// The whole source range of `e`: the smallest start and largest end of any node inside it (Boa's call spans
/// start at the argument list, so a call's own span misses its callee).
fn full_span(e: &Expression) -> Span {
    let mut f = SpanFold {
        start: e.span().start(),
        end: e.span().end(),
    };
    let _ = e.visit_with(&mut f);
    Span::new(f.start, f.end.max(f.start))
}

struct SpanFold {
    start: Position,
    end: Position,
}

impl<'ast> Visitor<'ast> for SpanFold {
    type BreakTy = ();
    fn visit_expression(&mut self, e: &'ast Expression) -> ControlFlow<()> {
        let s = e.span();
        self.start = self.start.min(s.start());
        self.end = self.end.max(s.end());
        e.visit_with(self)
    }
    fn visit_identifier(&mut self, id: &'ast Identifier) -> ControlFlow<()> {
        let s = id.span();
        self.start = self.start.min(s.start());
        self.end = self.end.max(s.end());
        ControlFlow::Continue(())
    }
}

fn squeeze(raw: &str, max: usize) -> String {
    let mut out = String::new();
    let mut ws = false;
    for c in raw.chars() {
        if c.is_whitespace() {
            ws = true;
            continue;
        }
        if ws && !out.is_empty() {
            out.push(' ');
        }
        ws = false;
        out.push(c);
    }
    if out.chars().count() > max {
        let cut: String = out.chars().take(max.saturating_sub(1)).collect();
        return format!("{cut}…");
    }
    out
}

pub fn is_relative(s: &str) -> bool {
    s.starts_with("./") || s.starts_with("../") || s.starts_with('/')
}

struct ImportCollector<'a> {
    i: &'a Interner,
    out: &'a mut Vec<String>,
}

impl<'ast> Visitor<'ast> for ImportCollector<'_> {
    type BreakTy = ();
    fn visit_import_call(&mut self, node: &'ast ImportCall) -> ControlFlow<()> {
        if let Some(s) = lit_str(node.specifier(), self.i) {
            if is_relative(&s) {
                self.out.push(s);
            }
        }
        node.visit_with(self)
    }
}

fn lit_str(e: &Expression, i: &Interner) -> Option<String> {
    match e {
        Expression::Literal(l) => match l.kind() {
            LiteralKind::String(s) => Some(i.resolve_expect(*s).to_string()),
            _ => None,
        },
        Expression::TemplateLiteral(t) => {
            let mut s = String::new();
            for el in t.elements() {
                match el {
                    TemplateElement::String(sym) => s.push_str(&i.resolve_expect(*sym).to_string()),
                    TemplateElement::Expr(_) => return None,
                }
            }
            Some(s)
        }
        Expression::Parenthesized(p) => lit_str(p.expression(), i),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------- bundle scan

/// Bundle-wide exports: file rel path → export name → binding.
pub type Exports = HashMap<String, HashMap<String, Bind>>;

/// Resolves `spec` imported by `from` (both bundle-relative) to a bundle-relative path (`None` when it leaves
/// the bundle root).
pub fn resolve_rel(from: &str, spec: &str) -> Option<String> {
    let mut parts: Vec<&str> = if spec.starts_with('/') {
        Vec::new()
    } else {
        let mut p: Vec<&str> = from.split('/').collect();
        p.pop();
        p
    };
    for c in spec.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            c => parts.push(c),
        }
    }
    Some(parts.join("/"))
}

/// Scans every unit; imports between units carry capabilities (re-exports, exported aliases). Findings are
/// sorted by file, line, column.
pub fn scan_units(units: &[Unit]) -> Vec<Finding> {
    let mut exports: Exports = HashMap::new();
    // fixpoint over re-export chains (a few rounds is plenty; each round is cheap)
    for _ in 0..4 {
        let mut next: Exports = HashMap::new();
        for u in units {
            if let Ok((m, i)) = &u.parsed {
                let b = bindings(u, m, i, &exports);
                next.insert(u.rel.clone(), b.exports);
            }
        }
        if next == exports {
            break;
        }
        exports = next;
    }
    let mut out = Vec::new();
    for u in units {
        out.extend(scan_unit(u, &exports));
    }
    out.sort_by(|a, b| (&a.file, a.line, a.col).cmp(&(&b.file, b.line, b.col)));
    out.dedup();
    out
}

/// One file on its own (imports of other files carry nothing).
pub fn scan_source(rel: &str, src: &str) -> Vec<Finding> {
    scan_units(&[Unit::parse(rel, src)])
}

fn scan_unit(u: &Unit, exports: &Exports) -> Vec<Finding> {
    let (m, i) = match &u.parsed {
        Ok(p) => p,
        Err(e) => {
            let line = e
                .split("line ")
                .nth(1)
                .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(1);
            return vec![Finding {
                kind: Kind::Dynamic,
                file: u.rel.clone(),
                line,
                col: 1,
                call: "parse".into(),
                detail: squeeze(e, 160),
                literal: false,
                note: Some("the file does not parse, so it was not scanned: review by hand".into()),
                link: None,
            }];
        }
    };
    let b = bindings(u, m, i, exports);
    let mut v = Scan {
        u,
        i,
        names: b.names,
        consumed: b.consumed,
        out: Vec::new(),
        calls: Vec::new(),
        facts: Facts::collect(m, i),
    };
    let _ = m.visit_with(&mut v);
    v.out
}

struct Bindings {
    names: HashMap<String, Bind>,
    exports: HashMap<String, Bind>,
    /// Start positions of alias right-hand sides (`const e = exec`): not reported as "used as a value".
    consumed: HashSet<(u32, u32)>,
}

fn pos_key(p: Position) -> (u32, u32) {
    (p.line_number(), p.column_number())
}

/// Imports, aliases (to a fixpoint) and exports of one file.
fn bindings(u: &Unit, m: &boa_engine::ast::Module, i: &Interner, exports: &Exports) -> Bindings {
    let mut names = globals();
    let s = |sym: Sym| i.resolve_expect(sym).to_string();
    // 1. imports
    for item in m.items().items() {
        if let ModuleItem::ImportDeclaration(d) = item {
            import_bindings(u, d, i, exports, &mut names);
        }
    }
    // 2. aliases
    let mut cands = AliasCollector { out: Vec::new() };
    let _ = m.visit_with(&mut cands);
    let mut consumed = HashSet::new();
    for _ in 0..6 {
        let mut changed = false;
        for (lhs, rhs) in &cands.out {
            if matches!(lhs, Lhs::Opaque) {
                continue;
            }
            let Some(b) = resolve(rhs, &names, i) else {
                continue;
            };
            consumed.insert(pos_key(rhs.span().start()));
            match lhs {
                Lhs::Name(n) => {
                    let n = s(*n);
                    if names.get(&n) != Some(&b) {
                        names.insert(n, b.clone());
                        changed = true;
                    }
                }
                Lhs::Opaque => {}
                Lhs::Destructure(pairs) => {
                    let Bind::Ns(ns) = b else { continue };
                    for (prop, local) in pairs {
                        if let Some(mb) = member(ns, &s(*prop)) {
                            let n = s(*local);
                            if names.get(&n) != Some(&mb) {
                                names.insert(n, mb);
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    // 3. exports
    let mut ex = HashMap::new();
    for item in m.items().items() {
        let ModuleItem::ExportDeclaration(e) = item else {
            continue;
        };
        match &**e {
            ExportDeclaration::List(specs) => {
                for sp in specs.iter() {
                    if let Some(b) = names.get(&s(sp.private_name())) {
                        ex.insert(s(sp.alias()), b.clone());
                    }
                }
            }
            ExportDeclaration::ReExport {
                kind, specifier, ..
            } => {
                let spec = s(specifier.sym());
                let source: Option<HashMap<String, Bind>> = match native_ns(&spec) {
                    Some(ns) => Some(
                        HERDR_CAPS
                            .iter()
                            .chain(FS_WRITES.iter())
                            .filter_map(|n| member(ns, n).map(|b| (n.to_string(), b)))
                            .collect(),
                    ),
                    None if is_relative(&spec) => resolve_rel(&u.rel, &spec)
                        .and_then(|p| exports.get(&p))
                        .cloned(),
                    None => None,
                };
                let Some(source) = source else { continue };
                match kind {
                    ReExportKind::Namespaced { name: None } => ex.extend(source),
                    ReExportKind::Namespaced { name: Some(n) } => {
                        if let Some(ns) = native_ns(&spec) {
                            ex.insert(s(*n), Bind::Ns(ns));
                        }
                    }
                    ReExportKind::Named { names: list } => {
                        for sp in list.iter() {
                            if let Some(b) = source.get(&s(sp.private_name())) {
                                ex.insert(s(sp.alias()), b.clone());
                            }
                        }
                    }
                }
            }
            ExportDeclaration::VarStatement(_) | ExportDeclaration::Declaration(_) => {
                // `export const e = exec`: the alias pass already bound `e`
                let mut here = Vec::new();
                let mut c = DeclNames { out: &mut here };
                let _ = e.visit_with(&mut c);
                for n in here {
                    let n = s(n);
                    if let Some(b) = names.get(&n) {
                        ex.insert(n, b.clone());
                    }
                }
            }
            _ => {}
        }
    }
    Bindings {
        names,
        exports: ex,
        consumed,
    }
}

fn import_bindings(
    u: &Unit,
    d: &ImportDeclaration,
    i: &Interner,
    exports: &Exports,
    names: &mut HashMap<String, Bind>,
) {
    let s = |sym: Sym| i.resolve_expect(sym).to_string();
    let spec = s(d.specifier().sym());
    if let Some(ns) = native_ns(&spec) {
        if let Some(def) = d.default() {
            names.insert(s(def.sym()), Bind::Ns(ns));
        }
        match d.kind() {
            ImportKind::Namespaced { binding } => {
                names.insert(s(binding.sym()), Bind::Ns(ns));
            }
            ImportKind::Named { names: list } => {
                for sp in list.iter() {
                    if let Some(b) = member(ns, &s(sp.export_name())) {
                        names.insert(s(sp.binding().sym()), b);
                    }
                }
            }
            ImportKind::DefaultOrUnnamed => {}
        }
        return;
    }
    if !is_relative(&spec) {
        return;
    }
    let Some(theirs) = resolve_rel(&u.rel, &spec).and_then(|p| exports.get(&p)) else {
        return;
    };
    if let ImportKind::Named { names: list } = d.kind() {
        for sp in list.iter() {
            if let Some(b) = theirs.get(&s(sp.export_name())) {
                names.insert(s(sp.binding().sym()), b.clone());
            }
        }
    }
}

/// What an expression evaluates to, when it is a capability or a namespace.
fn resolve(e: &Expression, names: &HashMap<String, Bind>, i: &Interner) -> Option<Bind> {
    match e {
        Expression::Identifier(id) => names.get(&i.resolve_expect(id.sym()).to_string()).cloned(),
        Expression::Parenthesized(p) => resolve(p.expression(), names, i),
        Expression::Await(a) => resolve(a.target(), names, i),
        Expression::ImportCall(c) => lit_str(c.specifier(), i)
            .and_then(|s| native_ns(&s))
            .map(Bind::Ns),
        Expression::PropertyAccess(PropertyAccess::Simple(sp)) => {
            let Some(Bind::Ns(ns)) = resolve(sp.target(), names, i) else {
                return None;
            };
            member(ns, &field_name(sp.field(), i)?)
        }
        Expression::Call(c) => {
            // `exec.bind(null)` → still exec
            if let Expression::PropertyAccess(PropertyAccess::Simple(sp)) = c.function() {
                if field_name(sp.field(), i).as_deref() == Some("bind") {
                    if let Some(b @ Bind::Cap(..)) = resolve(sp.target(), names, i) {
                        return Some(b);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

/// `x.name` / `x["name"]` → `name`; a computed non-literal key → `None`.
fn field_name(f: &PropertyAccessField, i: &Interner) -> Option<String> {
    match f {
        PropertyAccessField::Const(id) => Some(i.resolve_expect(id.sym()).to_string()),
        PropertyAccessField::Expr(e) => lit_str(e, i),
    }
}

enum Lhs {
    Name(Sym),
    /// `{ prop: local }` pairs of an object pattern.
    Destructure(Vec<(Sym, Sym)>),
    /// A pattern the alias pass cannot follow (computed key, rest, nested, array): never an alias.
    Opaque,
}

impl Lhs {
    fn destructure(p: &Pattern) -> Lhs {
        if plain_pattern(p) {
            Lhs::Destructure(pattern_pairs(p))
        } else {
            Lhs::Opaque
        }
    }
}

fn pattern_pairs(p: &Pattern) -> Vec<(Sym, Sym)> {
    let mut out = Vec::new();
    if let Pattern::Object(o) = p {
        for el in o.bindings() {
            if let ObjectPatternElement::SingleName {
                name: PropertyName::Literal(n),
                ident,
                ..
            } = el
            {
                out.push((n.sym(), ident.sym()));
            }
        }
    }
    out
}

/// A pattern whose every element is `{ name }` / `{ name: local }` (with or without a default): the only shape
/// the alias pass understands. Computed keys (`{ ["ex" + "ec"]: e }`), rest (`{ ...r }`), nested and array
/// patterns are not, so destructuring a namespace with them leaves the namespace escaping (reported).
fn plain_pattern(p: &Pattern) -> bool {
    match p {
        Pattern::Object(o) => o.bindings().iter().all(|el| {
            matches!(
                el,
                ObjectPatternElement::SingleName {
                    name: PropertyName::Literal(_),
                    ..
                }
            )
        }),
        Pattern::Array(_) => false,
    }
}

/// Every `x = rhs` (declarations and plain assignments) and `{a, b: c} = rhs`.
struct AliasCollector<'a> {
    out: Vec<(Lhs, &'a Expression)>,
}

impl<'ast> Visitor<'ast> for AliasCollector<'ast> {
    type BreakTy = ();
    fn visit_variable(&mut self, node: &'ast Variable) -> ControlFlow<()> {
        if let Some(init) = node.init() {
            match node.binding() {
                Binding::Identifier(id) => self.out.push((Lhs::Name(id.sym()), init)),
                Binding::Pattern(p) => self.out.push((Lhs::destructure(p), init)),
            }
        }
        node.visit_with(self)
    }
    fn visit_assign(&mut self, node: &'ast Assign) -> ControlFlow<()> {
        if node.op() == AssignOp::Assign {
            match node.lhs() {
                AssignTarget::Identifier(id) => self.out.push((Lhs::Name(id.sym()), node.rhs())),
                AssignTarget::Pattern(p) => self.out.push((Lhs::destructure(p), node.rhs())),
                AssignTarget::Access(_) => {}
            }
        }
        node.visit_with(self)
    }
}

/// Names a declaration binds (top level of an `export` declaration).
struct DeclNames<'a> {
    out: &'a mut Vec<Sym>,
}

impl<'ast> Visitor<'ast> for DeclNames<'_> {
    type BreakTy = ();
    fn visit_variable(&mut self, node: &'ast Variable) -> ControlFlow<()> {
        match node.binding() {
            Binding::Identifier(id) => self.out.push(id.sym()),
            Binding::Pattern(p) => self
                .out
                .extend(pattern_pairs(p).into_iter().map(|(_, l)| l)),
        }
        ControlFlow::Continue(())
    }
    fn visit_expression(&mut self, _: &'ast Expression) -> ControlFlow<()> {
        ControlFlow::Continue(())
    }
}

// ---------------------------------------------------------------------------------------------- main visit

struct Scan<'a> {
    u: &'a Unit,
    i: &'a Interner,
    names: HashMap<String, Bind>,
    consumed: HashSet<(u32, u32)>,
    out: Vec<Finding>,
    /// Callees of the calls being visited (innermost last).
    calls: Vec<String>,
    facts: Facts,
}

const DETAIL_MAX: usize = 160;
const ESCAPE_NOTE: &str =
    "capability used as a value (passed, stored or returned), so its calls are not visible here: review by hand";

impl Scan<'_> {
    fn name(&self, s: Sym) -> String {
        self.i.resolve_expect(s).to_string()
    }

    fn push(
        &mut self,
        kind: Kind,
        at: Position,
        call: &str,
        detail: String,
        literal: bool,
        note: Option<String>,
    ) {
        self.out.push(Finding {
            kind,
            file: self.u.rel.clone(),
            line: at.line_number(),
            col: at.column_number(),
            call: call.to_string(),
            detail,
            literal,
            note,
            link: None,
        });
    }

    /// An argument as shown: a literal string (quoted only when needed), else `${source}`.
    fn arg_text(&self, e: &Expression) -> (String, bool) {
        if let Some(s) = lit_str(e, self.i) {
            return (shell_quote(&s), true);
        }
        match e {
            Expression::Literal(l) if !matches!(l.kind(), LiteralKind::String(_)) => {
                (self.u.expr_text(e, 60), true)
            }
            _ => (format!("${{{}}}", self.u.expr_text(e, 60)), false),
        }
    }

    /// `[a, "b", …]` → `a b …`; anything else → `${expr}`.
    fn argv_text(&self, e: Option<&Expression>) -> (String, bool) {
        let Some(e) = e else {
            return (String::new(), true);
        };
        match e {
            Expression::ArrayLiteral(a) => {
                let mut lit = true;
                let parts: Vec<String> = a
                    .as_ref()
                    .iter()
                    .flatten()
                    .map(|x| {
                        let (t, l) = self.arg_text(x);
                        lit &= l;
                        t
                    })
                    .collect();
                (parts.join(" "), lit)
            }
            _ => (format!("${{{}}}", self.u.expr_text(e, 80)), false),
        }
    }

    /// The finding's detail for a call of capability `kind` with `args`.
    fn detail(&self, kind: Kind, args: &[Expression]) -> (String, bool, Option<String>) {
        let mut note = None;
        let (d, lit) = match kind {
            Kind::Exec => {
                let (cmd, l1) = args.first().map(|a| self.arg_text(a)).unwrap_or_default();
                let (argv, l2) = self.argv_text(args.get(1));
                if let Some(Expression::ObjectLiteral(o)) = args.get(2) {
                    for p in o.properties() {
                        if let PropertyDefinition::Property(PropertyName::Literal(n), v) = p {
                            if self.name(n.sym()) == "on" {
                                note = Some(format!("on machine {}", self.u.expr_text(v, 40)));
                            }
                        }
                    }
                }
                (format!("{cmd} {argv}").trim().to_string(), l1 && l2)
            }
            Kind::Hc => {
                let (argv, l) = self.argv_text(args.first());
                (format!("hc {argv}").trim().to_string(), l)
            }
            Kind::Fetch | Kind::FsWrite => {
                args.first().map(|a| self.arg_text(a)).unwrap_or_default()
            }
            Kind::Dynamic => {
                let parts: Vec<String> = args.iter().map(|a| self.u.expr_text(a, 60)).collect();
                (parts.join(", "), false)
            }
        };
        (squeeze(&d, DETAIL_MAX), lit, note)
    }

    fn report_call(
        &mut self,
        kind: Kind,
        call: &str,
        at: Position,
        args: &[Expression],
        note: Option<String>,
    ) {
        let (detail, literal, n2) = self.detail(kind, args);
        let note = match (note, n2) {
            (Some(a), Some(b)) => Some(format!("{a}; {b}")),
            (a, b) => a.or(b),
        };
        let note = if kind == Kind::Dynamic {
            Some(note.unwrap_or_else(|| "runs code built at run time: review by hand".into()))
        } else {
            note
        };
        self.push(kind, at, call, detail, literal, note);
    }

    fn escape(&mut self, at: Position, what: &str, src: String) {
        let src = match self.calls.last() {
            Some(f) => format!("{src} passed to {f}()"),
            None => src,
        };
        self.push(
            Kind::Dynamic,
            at,
            what,
            src,
            false,
            Some(ESCAPE_NOTE.into()),
        );
    }

    fn visit_args(&mut self, args: &[Expression]) -> ControlFlow<()> {
        for a in args {
            self.visit_expression(a)?;
        }
        ControlFlow::Continue(())
    }

    /// The callee of a call: a capability (with a note when reached through `.call`/`.apply`/an alias).
    fn callee(&self, f: &Expression) -> Option<(Kind, String, Option<String>)> {
        if let Some(Bind::Cap(k, shown)) = resolve(f, &self.names, self.i) {
            let note = match f {
                Expression::Identifier(id) => {
                    let n = self.name(id.sym());
                    let base = shown.rsplit('.').next().unwrap_or(&shown);
                    (n != base && n != shown).then(|| format!("via alias {n}"))
                }
                _ => None,
            };
            return Some((k, shown, note));
        }
        if let Expression::PropertyAccess(PropertyAccess::Simple(sp)) = f {
            let m = field_name(sp.field(), self.i)?;
            if m == "call" || m == "apply" {
                if let Some(Bind::Cap(k, shown)) = resolve(sp.target(), &self.names, self.i) {
                    return Some((k, shown, Some(format!("via .{m}()"))));
                }
            }
        }
        None
    }
}

impl<'ast> Visitor<'ast> for Scan<'_> {
    type BreakTy = ();

    fn visit_module_item(&mut self, node: &'ast ModuleItem) -> ControlFlow<()> {
        match node {
            ModuleItem::ImportDeclaration(d) => {
                let spec = self.name(d.specifier().sym());
                let kind = match native_ns(&spec) {
                    Some(Ns::ChildProcess) => Kind::Exec,
                    Some(Ns::Net) => Kind::Fetch,
                    // herdr: its calls are what matter; fs: reads are fine, write calls are reported
                    _ => return ControlFlow::Continue(()),
                };
                let at = match d.kind() {
                    ImportKind::Namespaced { binding } => Some(binding.span().start()),
                    ImportKind::Named { names } => {
                        names.first().map(|n| n.binding().span().start())
                    }
                    ImportKind::DefaultOrUnnamed => d.default().map(|x| x.span().start()),
                }
                .unwrap_or(Position::new(1, 1));
                self.push(
                    kind,
                    at,
                    "import",
                    spec,
                    true,
                    Some(
                        "imports a system module (not available in mmux: the mod fails to load)"
                            .into(),
                    ),
                );
                ControlFlow::Continue(())
            }
            ModuleItem::ExportDeclaration(e) => match &**e {
                ExportDeclaration::ReExport { specifier, .. } => {
                    let spec = self.name(specifier.sym());
                    if native_ns(&spec).is_some_and(|n| n != Ns::Herdr && n != Ns::Fs) {
                        self.push(
                            Kind::Dynamic,
                            Position::new(1, 1),
                            "export from",
                            spec,
                            true,
                            Some("re-exports a system module".into()),
                        );
                    }
                    ControlFlow::Continue(())
                }
                // `export { exec as run }`: the importing file is scanned with it
                ExportDeclaration::List(_) => ControlFlow::Continue(()),
                other => other.visit_with(self),
            },
            ModuleItem::StatementListItem(s) => s.visit_with(self),
        }
    }

    fn visit_call(&mut self, node: &'ast Call) -> ControlFlow<()> {
        if let Some((k, shown, note)) = self.callee(node.function()) {
            let at = full_span(node.function()).start();
            self.report_call(k, &shown, at, node.args(), note);
            return self.visit_args(node.args());
        }
        // remember the callee: a capability passed as an argument is shown as "passed to f()"
        self.calls.push(self.u.expr_text(node.function(), 60));
        let r = node.visit_with(self);
        self.calls.pop();
        r
    }

    fn visit_new(&mut self, node: &'ast New) -> ControlFlow<()> {
        let call = node.call();
        if let Some((Kind::Dynamic, shown, _)) = self.callee(call.function()) {
            self.report_call(
                Kind::Dynamic,
                &format!("new {shown}"),
                node.span().start(),
                call.args(),
                None,
            );
            return self.visit_args(call.args());
        }
        node.visit_with(self)
    }

    fn visit_tagged_template(&mut self, node: &'ast TaggedTemplate) -> ControlFlow<()> {
        if let Some((k, shown, note)) = self.callee(node.tag()) {
            let src = self.u.text(node.span(), DETAIL_MAX);
            self.push(k, node.span().start(), &shown, src, false, note);
            for e in node.exprs() {
                self.visit_expression(e)?;
            }
            return ControlFlow::Continue(());
        }
        node.visit_with(self)
    }

    fn visit_optional(&mut self, node: &'ast Optional) -> ControlFlow<()> {
        // `exec?.(…)`, `herdr?.exec(…)`, `herdr.exec?.(…)`
        let chain = node.chain();
        let target = resolve(node.target(), &self.names, self.i);
        let hit = match (
            &target,
            chain.first().map(|c| c.kind()),
            chain.get(1).map(|c| c.kind()),
        ) {
            (Some(Bind::Cap(k, s)), Some(OptionalOperationKind::Call { args }), _) => {
                Some((*k, s.clone(), &args[..]))
            }
            (
                Some(Bind::Ns(ns)),
                Some(OptionalOperationKind::SimplePropertyAccess { field }),
                Some(OptionalOperationKind::Call { args }),
            ) => match field_name(field, self.i).and_then(|f| member(*ns, &f)) {
                Some(Bind::Cap(k, s)) => Some((k, s, &args[..])),
                _ => None,
            },
            _ => None,
        };
        if let Some((k, s, args)) = hit {
            self.report_call(
                k,
                &s,
                node.span().start(),
                args,
                Some("optional call".into()),
            );
            return self.visit_args(args);
        }
        if target.is_some() && !matches!(target, Some(Bind::Ns(Ns::Global))) {
            // anything else on a capability / namespace through `?.`
            let src = self.u.text(node.span(), DETAIL_MAX);
            self.escape(node.span().start(), "?.", src);
            return ControlFlow::Continue(());
        }
        node.visit_with(self)
    }

    fn visit_import_call(&mut self, node: &'ast ImportCall) -> ControlFlow<()> {
        match lit_str(node.specifier(), self.i) {
            Some(s) if native_ns(&s).is_some() => {
                if !self.consumed.contains(&pos_key(node.span().start())) {
                    self.escape(node.span().start(), "import()", s);
                }
            }
            Some(_) => {}
            None => {
                let src = self.u.text(node.specifier().span(), DETAIL_MAX);
                self.push(
                    Kind::Dynamic,
                    node.span().start(),
                    "import()",
                    src,
                    false,
                    Some(
                        "imports a module whose name is computed at run time: review by hand"
                            .into(),
                    ),
                );
            }
        }
        node.visit_with(self)
    }

    fn visit_property_access(&mut self, node: &'ast PropertyAccess) -> ControlFlow<()> {
        let PropertyAccess::Simple(sp) = node else {
            return node.visit_with(self);
        };
        if let Some(Bind::Ns(ns)) = resolve(sp.target(), &self.names, self.i) {
            match field_name(sp.field(), self.i) {
                Some(f) => {
                    if let Some(Bind::Cap(_, shown)) = member(ns, &f) {
                        // a capability read as a value (calls were handled in visit_call)
                        if !self.consumed.contains(&pos_key(sp.span().start()))
                            && !self.consumed.contains(&pos_key(sp.target().span().start()))
                        {
                            let src = self.u.text(sp.span(), DETAIL_MAX);
                            self.escape(sp.span().start(), &shown, src);
                        }
                    }
                    // `import("herdr").then(…)`: the namespace flows into a callback
                    if member(ns, &f).is_none() && matches!(sp.target(), Expression::ImportCall(_))
                    {
                        let src = self.u.text(sp.span(), DETAIL_MAX);
                        self.escape(sp.target().span().start(), "import()", src);
                    }
                    // `herdr.agents`, `globalThis.foo`: nothing to report; don't descend into the namespace
                    ControlFlow::Continue(())
                }
                None if ns == Ns::Global && is_symbol_key(sp.field(), self.i) => {
                    // `globalThis[Symbol.for("x")]`: a symbol-keyed slot is never fetch/eval/Function
                    self.visit_property_access_field(sp.field())
                }
                None => {
                    let shown = match ns {
                        Ns::Global => "globalThis[…]",
                        _ => "namespace[…]",
                    };
                    let src = self.u.text(sp.span(), DETAIL_MAX);
                    self.push(
                        Kind::Dynamic,
                        sp.span().start(),
                        shown,
                        src,
                        false,
                        Some(
                            "computed member access on a capability namespace: review by hand"
                                .into(),
                        ),
                    );
                    match sp.field() {
                        PropertyAccessField::Expr(e) => self.visit_expression(e),
                        PropertyAccessField::Const(_) => ControlFlow::Continue(()),
                    }
                }
            }
        } else {
            // `x.constructor`: from any function it is the Function constructor (`(() => {}).constructor(src)`
            // runs code built at run time, which can `import("herdr")`). `.constructor.name` / `.prototype` are
            // plain reads.
            let field = field_name(sp.field(), self.i);
            if let Expression::PropertyAccess(PropertyAccess::Simple(inner)) = sp.target() {
                if matches!(field.as_deref(), Some("name" | "prototype"))
                    && field_name(inner.field(), self.i).as_deref() == Some("constructor")
                {
                    return self.visit_expression(inner.target());
                }
            }
            if let (None, PropertyAccessField::Expr(k)) = (&field, sp.field()) {
                self.computed_key(sp.target(), k, sp.span());
            }
            if field.as_deref() == Some("constructor") {
                let src = self.u.text(sp.span(), DETAIL_MAX);
                self.push(
                    Kind::Dynamic,
                    sp.span().start(),
                    ".constructor",
                    src,
                    false,
                    Some(
                        "`.constructor` of a function is the Function constructor (runs code built at run time): review by hand"
                            .into(),
                    ),
                );
            }
            // `foo.exec` on anything else is not a capability: visit the target and a computed key only
            self.visit_expression(sp.target())?;
            match sp.field() {
                PropertyAccessField::Expr(e) => self.visit_expression(e),
                PropertyAccessField::Const(_) => ControlFlow::Continue(()),
            }
        }
    }

    fn visit_identifier(&mut self, node: &'ast Identifier) -> ControlFlow<()> {
        // reached only in value positions (bindings, property names and callees are skipped)
        if self.consumed.contains(&pos_key(node.span().start())) {
            return ControlFlow::Continue(());
        }
        let n = self.name(node.sym());
        let shown = match self.names.get(&n) {
            Some(Bind::Cap(_, s)) => s.clone(),
            Some(Bind::Ns(Ns::Herdr | Ns::ChildProcess | Ns::Fs | Ns::Net)) => n.clone(),
            _ => return ControlFlow::Continue(()),
        };
        self.escape(node.span().start(), &shown, n);
        ControlFlow::Continue(())
    }

    fn visit_variable(&mut self, node: &'ast Variable) -> ControlFlow<()> {
        if let Binding::Pattern(p) = node.binding() {
            self.visit_pattern(p)?;
        }
        match node.init() {
            Some(init) if self.consumed.contains(&pos_key(init.span().start())) => {
                ControlFlow::Continue(())
            }
            Some(init) => self.visit_expression(init),
            None => ControlFlow::Continue(()),
        }
    }

    fn visit_assign(&mut self, node: &'ast Assign) -> ControlFlow<()> {
        match node.lhs() {
            AssignTarget::Identifier(_) => {}
            AssignTarget::Access(a) => self.visit_property_access(a)?,
            AssignTarget::Pattern(p) => self.visit_pattern(p)?,
        }
        if self.consumed.contains(&pos_key(node.rhs().span().start())) {
            return ControlFlow::Continue(());
        }
        self.visit_expression(node.rhs())
    }

    fn visit_pattern(&mut self, node: &'ast Pattern) -> ControlFlow<()> {
        // binding names are not uses; default values and computed keys are
        match node {
            Pattern::Object(o) => {
                for el in o.bindings() {
                    match el {
                        ObjectPatternElement::SingleName {
                            name, default_init, ..
                        } => {
                            self.pattern_key(name);
                            self.visit_property_name(name)?;
                            if let Some(d) = default_init {
                                self.visit_expression(d)?;
                            }
                        }
                        ObjectPatternElement::Pattern {
                            name,
                            pattern,
                            default_init,
                        } => {
                            self.pattern_key(name);
                            self.visit_property_name(name)?;
                            self.visit_pattern(pattern)?;
                            if let Some(d) = default_init {
                                self.visit_expression(d)?;
                            }
                        }
                        _ => {}
                    }
                }
            }
            Pattern::Array(a) => {
                for el in a.bindings() {
                    match el {
                        ArrayPatternElement::SingleName {
                            default_init: Some(d),
                            ..
                        } => self.visit_expression(d)?,
                        ArrayPatternElement::Pattern {
                            pattern,
                            default_init,
                        } => {
                            self.visit_pattern(pattern)?;
                            if let Some(d) = default_init {
                                self.visit_expression(d)?;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        ControlFlow::Continue(())
    }

    fn visit_binding(&mut self, node: &'ast Binding) -> ControlFlow<()> {
        match node {
            Binding::Identifier(_) => ControlFlow::Continue(()),
            Binding::Pattern(p) => self.visit_pattern(p),
        }
    }

    fn visit_property_name(&mut self, node: &'ast PropertyName) -> ControlFlow<()> {
        match node {
            PropertyName::Literal(_) => ControlFlow::Continue(()),
            PropertyName::Computed(e) => self.visit_expression(e),
        }
    }

    fn visit_with(&mut self, node: &'ast With) -> ControlFlow<()> {
        let src = self.u.text(node.expression().span(), DETAIL_MAX);
        self.push(
            Kind::Dynamic,
            node.expression().span().start(),
            "with",
            src,
            false,
            Some("`with` makes every name lookup dynamic: review by hand".into()),
        );
        node.visit_with(self)
    }
}

// ---------------------------------------------------------------------------------------------- computed keys

/// Keys that reach the Function constructor or rewire prototypes when computed at run time.
const SPOOKY_KEYS: &[&str] = &["constructor", "__proto__", "prototype"];

/// Global constructors: a computed key on one is as suspect as on any other function.
const BUILTIN_FUNCTIONS: &[&str] = &[
    "Function", "Object", "Array", "String", "Number", "Boolean", "Symbol", "BigInt", "Promise", "Map", "Set",
    "WeakMap", "WeakSet", "Date", "RegExp", "Error", "Proxy",
];

impl Scan<'_> {
    /// `target[k]` with a key that is not a plain string literal (S3).
    fn computed_key(&mut self, target: &Expression, k: &Expression, span: Span) {
        if is_symbol_key(&PropertyAccessField::Expr(Box::new(k.clone())), self.i) {
            return;
        }
        let folded = fold(k, &self.facts, self.i, 0).and_then(Folded::into_string);
        let note = match folded.as_deref() {
            Some(key) if SPOOKY_KEYS.contains(&key) => format!(
                "a computed key that spells `{key}` (built at run time to hide it from review): review by hand"
            ),
            Some(_) => return,
            None if self.is_function_value(target) => {
                "computed member access on a function or class (the key could be `constructor`, which runs code built at run time): review by hand".to_string()
            }
            None => return,
        };
        let src = self.u.text(span, DETAIL_MAX);
        self.push(Kind::Dynamic, span.start(), "[…]", src, false, Some(note));
    }

    /// `{ constructor: C } = f` (or a computed key that folds to a spooky one) in a destructuring pattern.
    fn pattern_key(&mut self, name: &PropertyName) {
        let (key, start, end) = match name {
            PropertyName::Literal(id) => (Some(self.name(id.sym())), None, None),
            PropertyName::Computed(e) => (
                fold(e, &self.facts, self.i, 0).and_then(Folded::into_string),
                Some(e.span().start()),
                Some(e.span()),
            ),
        };
        let Some(key) = key else { return };
        let spooky = match name {
            PropertyName::Literal(_) => key == "constructor",
            PropertyName::Computed(_) => SPOOKY_KEYS.contains(&key.as_str()),
        };
        if !spooky {
            return;
        }
        let (at, src) = match (start, end) {
            (Some(at), Some(sp)) => (at, self.u.text(sp, DETAIL_MAX)),
            _ => match name {
                PropertyName::Literal(id) => (id.span().start(), key.clone()),
                PropertyName::Computed(_) => return,
            },
        };
        self.push(
            Kind::Dynamic,
            at,
            "{ constructor }",
            src,
            false,
            Some(format!(
                "destructuring `{key}` (of a function: the Function constructor, which runs code built at run time): review by hand"
            )),
        );
    }

    fn is_function_value(&self, e: &Expression) -> bool {
        match e {
            Expression::FunctionExpression(_)
            | Expression::ArrowFunction(_)
            | Expression::AsyncArrowFunction(_)
            | Expression::GeneratorExpression(_)
            | Expression::AsyncFunctionExpression(_)
            | Expression::AsyncGeneratorExpression(_)
            | Expression::ClassExpression(_) => true,
            Expression::Parenthesized(p) => self.is_function_value(p.expression()),
            Expression::Identifier(id) => {
                let n = self.name(id.sym());
                self.facts.fns.contains(&n) || BUILTIN_FUNCTIONS.contains(&n.as_str())
            }
            _ => false,
        }
    }
}

/// A value the constant folder knows.
#[derive(Debug, Clone, PartialEq)]
enum Folded {
    Str(String),
    Num(f64),
    Arr(Vec<String>),
}

impl Folded {
    fn into_string(self) -> Option<String> {
        match self {
            Folded::Str(s) => Some(s),
            Folded::Num(n) => Some(num_str(n)),
            Folded::Arr(v) => Some(v.join(",")),
        }
    }
}

fn num_str(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

/// Folding stops this deep, and at strings / arrays this long (a key is short).
const FOLD_DEPTH: usize = 32;
const FOLD_MAX: usize = 256;

/// What the scanner knows about a file's names, flow-insensitively: `const`/`let`/`var` names initialised with
/// a foldable value and never assigned again, and names bound to functions or classes.
#[derive(Default)]
struct Facts {
    consts: HashMap<String, Folded>,
    fns: HashSet<String>,
}

impl Facts {
    fn collect(m: &boa_engine::ast::Module, i: &Interner) -> Facts {
        let mut c = FactCollector {
            i,
            inits: HashMap::new(),
            assigned: HashSet::new(),
            fns: HashSet::new(),
        };
        let _ = m.visit_with(&mut c);
        let mut facts = Facts {
            consts: HashMap::new(),
            fns: c.fns,
        };
        // to a fixpoint: `const a = "con"; const b = a + "structor"`
        for _ in 0..8 {
            let mut changed = false;
            for (name, inits) in &c.inits {
                if c.assigned.contains(name) || facts.consts.contains_key(name) || inits.len() != 1 {
                    continue;
                }
                let Some(init) = inits[0] else { continue };
                if let Some(v) = fold(init, &facts, i, 0) {
                    facts.consts.insert(name.clone(), v);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        facts
    }
}

struct FactCollector<'a, 'ast> {
    i: &'a Interner,
    /// name → initialisers of each declaration (`None`: declared without one)
    inits: HashMap<String, Vec<Option<&'ast Expression>>>,
    assigned: HashSet<String>,
    fns: HashSet<String>,
}

impl<'ast> Visitor<'ast> for FactCollector<'_, 'ast> {
    type BreakTy = ();
    fn visit_variable(&mut self, node: &'ast Variable) -> ControlFlow<()> {
        if let Binding::Identifier(id) = node.binding() {
            let n = self.i.resolve_expect(id.sym()).to_string();
            let init = node.init();
            if let Some(e) = init {
                let mut e = e;
                while let Expression::Parenthesized(p) = e {
                    e = p.expression();
                }
                if matches!(
                    e,
                    Expression::FunctionExpression(_)
                        | Expression::ArrowFunction(_)
                        | Expression::AsyncArrowFunction(_)
                        | Expression::GeneratorExpression(_)
                        | Expression::AsyncFunctionExpression(_)
                        | Expression::AsyncGeneratorExpression(_)
                        | Expression::ClassExpression(_)
                ) {
                    self.fns.insert(n.clone());
                }
            }
            self.inits.entry(n).or_default().push(init);
        }
        node.visit_with(self)
    }
    fn visit_assign(&mut self, node: &'ast Assign) -> ControlFlow<()> {
        if let AssignTarget::Identifier(id) = node.lhs() {
            self.assigned.insert(self.i.resolve_expect(id.sym()).to_string());
        }
        node.visit_with(self)
    }
    fn visit_function_declaration(&mut self, node: &'ast FunctionDeclaration) -> ControlFlow<()> {
        self.fns.insert(self.i.resolve_expect(node.name().sym()).to_string());
        node.visit_with(self)
    }
    fn visit_generator_declaration(&mut self, node: &'ast GeneratorDeclaration) -> ControlFlow<()> {
        self.fns.insert(self.i.resolve_expect(node.name().sym()).to_string());
        node.visit_with(self)
    }
    fn visit_async_function_declaration(
        &mut self,
        node: &'ast AsyncFunctionDeclaration,
    ) -> ControlFlow<()> {
        self.fns.insert(self.i.resolve_expect(node.name().sym()).to_string());
        node.visit_with(self)
    }
    fn visit_async_generator_declaration(
        &mut self,
        node: &'ast AsyncGeneratorDeclaration,
    ) -> ControlFlow<()> {
        self.fns.insert(self.i.resolve_expect(node.name().sym()).to_string());
        node.visit_with(self)
    }
    fn visit_class_declaration(&mut self, node: &'ast ClassDeclaration) -> ControlFlow<()> {
        self.fns.insert(self.i.resolve_expect(node.name().sym()).to_string());
        node.visit_with(self)
    }
}

/// A small constant folder for property keys: string / number literals, `+`, template literals, a `const` that
/// holds one, array literals, and `.join` / `.concat` / `.split` / `.reverse` / `.toLowerCase` /
/// `.toUpperCase` / `.trim`, `String(x)` and `String.fromCharCode(n…)` of those. `None`: not a constant.
fn fold(e: &Expression, facts: &Facts, i: &Interner, depth: usize) -> Option<Folded> {
    if depth > FOLD_DEPTH {
        return None;
    }
    let d = depth + 1;
    let s = |e: &Expression| fold(e, facts, i, d).and_then(Folded::into_string);
    let cap = |v: Folded| -> Option<Folded> {
        let len = match &v {
            Folded::Str(s) => s.len(),
            Folded::Arr(a) => a.iter().map(String::len).sum::<usize>() + a.len(),
            Folded::Num(_) => 0,
        };
        (len <= FOLD_MAX).then_some(v)
    };
    match e {
        Expression::Literal(l) => match l.kind() {
            LiteralKind::String(sym) => cap(Folded::Str(i.resolve_expect(*sym).to_string())),
            LiteralKind::Num(n) => Some(Folded::Num(*n)),
            LiteralKind::Int(n) => Some(Folded::Num(f64::from(*n))),
            _ => None,
        },
        Expression::Parenthesized(p) => fold(p.expression(), facts, i, d),
        Expression::Identifier(id) => facts
            .consts
            .get(&i.resolve_expect(id.sym()).to_string())
            .cloned(),
        Expression::TemplateLiteral(t) => {
            let mut out = String::new();
            for el in t.elements() {
                match el {
                    TemplateElement::String(sym) => out.push_str(&i.resolve_expect(*sym).to_string()),
                    TemplateElement::Expr(x) => out.push_str(&s(x)?),
                }
            }
            cap(Folded::Str(out))
        }
        Expression::Binary(b) if b.op() == BinaryOp::Arithmetic(ArithmeticOp::Add) => {
            let l = fold(b.lhs(), facts, i, d)?;
            let r = fold(b.rhs(), facts, i, d)?;
            match (l, r) {
                (Folded::Num(a), Folded::Num(b)) => Some(Folded::Num(a + b)),
                (l, r) => cap(Folded::Str(l.into_string()? + &r.into_string()?)),
            }
        }
        Expression::ArrayLiteral(a) => {
            let mut out = Vec::new();
            for el in a.as_ref() {
                out.push(s(el.as_ref()?)?);
            }
            cap(Folded::Arr(out))
        }
        Expression::Call(c) => {
            let args = c.args();
            if let Expression::Identifier(id) = c.function() {
                if i.resolve_expect(id.sym()).to_string() == "String" && args.len() == 1 {
                    return cap(Folded::Str(s(&args[0])?));
                }
                return None;
            }
            let Expression::PropertyAccess(PropertyAccess::Simple(sp)) = c.function() else {
                return None;
            };
            let method = field_name(sp.field(), i)?;
            if method == "fromCharCode" {
                let Expression::Identifier(id) = sp.target() else { return None };
                if i.resolve_expect(id.sym()).to_string() != "String" {
                    return None;
                }
                let mut out = String::new();
                for a in args {
                    let Folded::Num(n) = fold(a, facts, i, d)? else { return None };
                    out.push(char::from_u32(n as u32)?);
                }
                return cap(Folded::Str(out));
            }
            let target = fold(sp.target(), facts, i, d)?;
            match (method.as_str(), target) {
                ("join", Folded::Arr(v)) => {
                    let sep = match args.first() {
                        Some(a) => s(a)?,
                        None => ",".into(),
                    };
                    cap(Folded::Str(v.join(&sep)))
                }
                ("concat", Folded::Str(mut t)) => {
                    for a in args {
                        t.push_str(&s(a)?);
                    }
                    cap(Folded::Str(t))
                }
                ("concat", Folded::Arr(mut v)) => {
                    for a in args {
                        match fold(a, facts, i, d)? {
                            Folded::Arr(more) => v.extend(more),
                            other => v.push(other.into_string()?),
                        }
                    }
                    cap(Folded::Arr(v))
                }
                ("split", Folded::Str(t)) => {
                    let sep = s(args.first()?)?;
                    let parts = if sep.is_empty() {
                        t.chars().map(String::from).collect()
                    } else {
                        t.split(sep.as_str()).map(String::from).collect()
                    };
                    cap(Folded::Arr(parts))
                }
                ("reverse", Folded::Arr(mut v)) => {
                    v.reverse();
                    Some(Folded::Arr(v))
                }
                ("toLowerCase", Folded::Str(t)) => Some(Folded::Str(t.to_lowercase())),
                ("toUpperCase", Folded::Str(t)) => Some(Folded::Str(t.to_uppercase())),
                ("trim", Folded::Str(t)) => Some(Folded::Str(t.trim().to_string())),
                ("toString", v) => cap(Folded::Str(v.into_string()?)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// `Symbol.for("…")` / `Symbol("…")` / `Symbol.iterator`-style keys.
fn is_symbol_key(f: &PropertyAccessField, i: &Interner) -> bool {
    let PropertyAccessField::Expr(e) = f else {
        return false;
    };
    let callee = match &**e {
        Expression::Call(c) => c.function(),
        other => other,
    };
    let root = match callee {
        Expression::PropertyAccess(PropertyAccess::Simple(sp)) => sp.target(),
        other => other,
    };
    matches!(root, Expression::Identifier(id) if i.resolve_expect(id.sym()).to_string() == "Symbol")
}

/// `a b` → `'a b'`; plain words unchanged.
fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,~".contains(c))
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}
