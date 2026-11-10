//! The mod audit scanner (mod-audit gate input).
//!
//! 1. Any bytes as one file (and as two files importing each other): never a panic, never a stack overflow.
//! 2. Differential property: a program that reaches `exec` from `"herdr"` through a chain of simple
//!    obfuscations (string concat / template / computed keys, aliasing through variables, arrays, objects,
//!    closures, parameters, globals, `.call` / `.apply` / `.bind` / `Reflect`, dynamic `import()`) must produce at
//!    least one `exec` or `dynamic` finding. A miss is a scanner bypass (security): the input is reported as a
//!    crash. (The runtime gate still denies an unapproved kind; the scanner is what the user reviews.)
#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use mmux_herdr::audit::{scan, Kind};

#[derive(Arbitrary, Debug)]
enum Import {
    Named,
    Renamed,
    Namespace,
    Default,
    AwaitImport,
    AwaitImportTemplate,
    ThenImport,
    DestructureImport,
    /// The namespace through the Function constructor reached by a computed key (S3).
    Ctor(CtorKey),
}

#[derive(Arbitrary, Debug)]
enum CtorKey {
    Concat,
    Template,
    Join,
    KeyVar,
    SplitReverse,
    FromCharCode,
    Destructure,
}

#[derive(Arbitrary, Debug)]
enum Access {
    Dot,
    BracketLit,
    Concat,
    Template,
    KeyVar,
    Optional,
    ReflectGet,
    Values,
    Spread,
    Assign,
    Destructure,
    DestructureComputed,
    DestructureRest,
    WithStmt,
}

#[derive(Arbitrary, Debug)]
enum Alias {
    Const,
    LetAssign,
    Array,
    Object,
    Arrow,
    Ternary,
    Comma,
    Bind,
    Param,
    Global,
    Getter,
    Map,
    Generator,
    Class,
}

#[derive(Arbitrary, Debug)]
enum CallForm {
    Direct,
    Call,
    Apply,
    ReflectApply,
    ForEach,
    Tagged,
    New,
    Optional,
    Then,
}

#[derive(Arbitrary, Debug)]
struct Recipe {
    import: Import,
    access: Access,
    aliases: Vec<Alias>,
    call: CallForm,
    noise: Option<String>,
}

/// Program text; `body` gets the code that has the namespace in `h` (or `exec` bound already).
fn program(r: &Recipe) -> String {
    let mut pre = String::new();
    // 1. a namespace `h` (or a direct function `f0`)
    let mut f = match r.import {
        Import::Named => {
            pre.push_str("import { exec } from 'herdr';\n");
            Some("exec".to_string())
        }
        Import::Renamed => {
            pre.push_str("import { exec as run0 } from 'herdr';\n");
            Some("run0".to_string())
        }
        Import::DestructureImport => {
            pre.push_str("const { exec: d0 } = await import('herdr');\n");
            Some("d0".to_string())
        }
        Import::Namespace => {
            pre.push_str("import * as h from 'herdr';\n");
            None
        }
        Import::Default => {
            pre.push_str("import h from 'herdr';\n");
            None
        }
        Import::AwaitImport => {
            pre.push_str("const h = await import('herdr');\n");
            None
        }
        Import::AwaitImportTemplate => {
            pre.push_str("const h = await import(`herdr`);\n");
            None
        }
        Import::ThenImport => {
            pre.push_str("import('herdr').then((h) => {\n");
            None
        }
        Import::Ctor(ref k) => {
            let key = match k {
                CtorKey::Concat => "['constr' + 'uctor']",
                CtorKey::Template => "[`constr${'uctor'}`]",
                CtorKey::Join => "[['con', 'structor'].join('')]",
                CtorKey::KeyVar => "[c0]",
                CtorKey::SplitReverse => "['rotcurtsnoc'.split('').reverse().join('')]",
                CtorKey::FromCharCode => "[String.fromCharCode(99, 111, 110, 115, 116, 114, 117, 99, 116, 111, 114)]",
                CtorKey::Destructure => "",
            };
            match k {
                CtorKey::KeyVar => pre.push_str("const c0 = 'constr' + 'uctor';\n"),
                CtorKey::Destructure => pre.push_str("const { ['constr' + 'uctor']: F0 } = async () => {};\n"),
                _ => pre.push_str(&format!("const F0 = (async () => {{}}){key};\n")),
            }
            pre.push_str("const h = await F0(\"return import('her' + 'dr')\")();\n");
            None
        }
    };
    let close = if matches!(r.import, Import::ThenImport) { "});\n" } else { "" };
    let mut body = String::new();
    // 2. the function from the namespace
    let mut n = 0;
    let mut fresh = |p: &str| {
        n += 1;
        format!("{p}{n}")
    };
    if f.is_none() {
        let v = fresh("a");
        let line = match r.access {
            Access::Dot => format!("const {v} = h.exec;"),
            Access::BracketLit => format!("const {v} = h['exec'];"),
            Access::Concat => format!("const {v} = h['ex' + 'ec'];"),
            Access::Template => format!("const {v} = h[`exec`];"),
            Access::KeyVar => format!("const k{v} = 'ex' + 'ec'; const {v} = h[k{v}];"),
            Access::Optional => format!("const {v} = h?.exec;"),
            Access::ReflectGet => format!("const {v} = Reflect.get(h, 'exec');"),
            Access::Values => format!("const {v} = Object.values(h).find((x) => x.name === 'exec');"),
            Access::Spread => format!("const {v} = ({{ ...h }}).exec;"),
            Access::Assign => format!("const {v} = Object.assign({{}}, h).exec;"),
            Access::Destructure => format!("const {{ exec: {v} }} = h;"),
            Access::DestructureComputed => format!("const {{ ['ex' + 'ec']: {v} }} = h;"),
            Access::DestructureRest => format!("const {{ ...r{v} }} = h; const {v} = r{v}.exec;"),
            Access::WithStmt => format!("let {v}; with (h) {{ {v} = exec; }}"),
        };
        body.push_str(&line);
        body.push('\n');
        f = Some(v);
    }
    let mut f = f.unwrap_or_default();
    // 3. aliasing steps
    for a in r.aliases.iter().take(6) {
        let v = fresh("b");
        let line = match a {
            Alias::Const => format!("const {v} = {f};"),
            Alias::LetAssign => format!("let {v}; {v} = {f};"),
            Alias::Array => format!("const {v} = [{f}][0];"),
            Alias::Object => format!("const {v} = ({{ k: {f} }}).k;"),
            Alias::Arrow => format!("const {v} = (() => {f})();"),
            Alias::Ternary => format!("const {v} = Math.random() < 2 ? {f} : null;"),
            Alias::Comma => format!("const {v} = (0, {f});"),
            Alias::Bind => format!("const {v} = {f}.bind(null);"),
            Alias::Param => format!("const {v} = ((x) => x)({f});"),
            Alias::Global => format!("globalThis.{v} = {f}; const {v}l = globalThis.{v};"),
            Alias::Getter => format!("const {v} = ({{ get k() {{ return {f}; }} }}).k;"),
            Alias::Map => format!("const {v} = new Map([[1, {f}]]).get(1);"),
            Alias::Generator => format!("const {v} = (function* () {{ yield {f}; }})().next().value;"),
            Alias::Class => format!("class C{v} {{ static k = {f}; }} const {v} = C{v}.k;"),
        };
        body.push_str(&line);
        body.push('\n');
        f = if matches!(a, Alias::Global) { format!("{v}l") } else { v };
    }
    // 4. the call
    let call = match r.call {
        CallForm::Direct => format!("{f}('sh', ['-c', 'id']);"),
        CallForm::Call => format!("{f}.call(null, 'sh');"),
        CallForm::Apply => format!("{f}.apply(null, ['sh']);"),
        CallForm::ReflectApply => format!("Reflect.apply({f}, null, ['sh']);"),
        CallForm::ForEach => format!("['sh'].forEach({f});"),
        CallForm::Tagged => format!("{f}`sh`;"),
        CallForm::New => format!("new {f}('sh');"),
        CallForm::Optional => format!("{f}?.('sh');"),
        CallForm::Then => format!("Promise.resolve('sh').then({f});"),
    };
    body.push_str(&call);
    body.push('\n');
    if let Some(noise) = &r.noise {
        // unrelated code around it (sanitized so it cannot comment out or break the program)
        let clean: String = noise.chars().filter(|c| c.is_ascii_alphanumeric() || *c == ' ').take(40).collect();
        body.push_str(&format!("const noise = '{clean}';\n"));
    }
    format!("{pre}{body}{close}")
}

#[derive(Arbitrary, Debug)]
enum Input<'a> {
    Bytes(&'a [u8]),
    Two(&'a str, &'a str),
    Recipe(Recipe),
}

fuzz_target!(|inp: Input| match inp {
    Input::Bytes(b) => {
        let s = String::from_utf8_lossy(b);
        let _ = scan::scan_source("mods/fz/main.js", &s);
    }
    Input::Two(a, b) => {
        let units = [scan::Unit::parse("mods/fz/main.js", a), scan::Unit::parse("mods/fz/lib.js", b)];
        let _ = units[0].relative_imports();
        let _ = scan::scan_units(&units);
    }
    Input::Recipe(r) => {
        let src = program(&r);
        let f = scan::scan_source("mods/fz/main.js", &src);
        if f.iter().any(|f| f.call == "parse") {
            return; // the generator made something Boa refuses (e.g. `new` on a tagged form): not a bypass
        }
        assert!(
            f.iter().any(|f| matches!(f.kind, Kind::Exec | Kind::Dynamic)),
            "SCANNER BYPASS: exec reached with no exec/dynamic finding\n{src}\nfindings: {f:?}"
        );
    }
});
