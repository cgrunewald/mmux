//! Shared by the fuzz targets (`#[path = "common.rs"] mod common;`).
#![allow(dead_code)]

use arbitrary::Arbitrary;

/// Hostile JS fragments (also `fuzz/dict/js.dict`): structure the fuzzer would take long to find.
pub const FRAGMENTS: &[&str] = &[
    "(", ")", "{", "}", "[", "]", ";", ",", "await ", "return ", "mmux.", "notify(", "machine(", ").call(", "sleep(",
    "'x'", "1e308", "NaN", "-1", "null", "undefined", "for(;;)", "while(0)", "=>", "function(){", "throw ", "new ",
    "Proxy(", "Symbol()", "10n", "this", "globalThis.", "Object.prototype.", "=", "x", "`${", "}`", "/re/", "//", "\n",
    ".sort(", "()=>Math.random()-0.5", ".constructor", "JSON.stringify(", "JSON.parse(", "Array(", ".fill(", ".join(",
    "Promise.resolve()", ".then(", "async ", "yield ", "function*", "class ", "extends ", "super", "get ", "set ",
    "Object.defineProperty(", "Reflect.", "eval(", "Function(", "import(", "delete ", "typeof ", "...", "?.", "??",
    "**", "<<", ">>>", "instanceof ", "in ", "of ", "let ", "const ", "var ", "o", "a", "1", "0", "2**32",
    ".length", ".repeat(", ".padStart(", "String.fromCharCode(", "\\u{10FFFF}", "\\ud800", "label:", "break ",
    "continue ", "switch(", "case ", "default:", "try{", "}catch(e){", "}finally{", "with(", "debugger;",
];

/// A JS value as source text (any shape a native might choke on).
#[derive(Arbitrary, Debug)]
pub enum Arg {
    Int(i64),
    Num(f64),
    Str(String),
    Special(u8),
    Arr(Vec<Arg>),
    Obj(Vec<(String, Arg)>),
}

const SPECIALS: &[&str] = &[
    "undefined", "null", "NaN", "Infinity", "-Infinity", "-0", "10n", "Symbol('s')", "(()=>{throw 1})",
    "({get x(){throw 1}})", "({toString(){throw 1}})", "((o)=>(o.o=o,o))({})", "new Proxy({}, {})",
    "(()=>{const a=[];a.length=2**32-1;return a})()", "(()=>{let o={};for(let i=0;i<5000;i++)o={a:o};return o})()",
    "mmux", "globalThis", "Object.prototype", "[].constructor", "new Uint8Array(4)", "new ArrayBuffer(8)",
    "new Date(NaN)", "/x/g", "new Map([[1,2]])", "Promise.reject(1)", "new Error('e')",
];

impl Arg {
    pub fn js(&self, depth: usize) -> String {
        if depth > 6 {
            return "0".into();
        }
        match self {
            Arg::Int(n) => format!("{n}"),
            Arg::Num(f) => {
                if f.is_nan() {
                    "NaN".into()
                } else if f.is_infinite() {
                    if *f > 0.0 { "Infinity".into() } else { "-Infinity".into() }
                } else {
                    format!("{f:e}")
                }
            }
            Arg::Str(s) => serde_json::to_string(s).unwrap_or_default(),
            Arg::Special(k) => SPECIALS[*k as usize % SPECIALS.len()].into(),
            Arg::Arr(v) => format!("[{}]", v.iter().take(8).map(|a| a.js(depth + 1)).collect::<Vec<_>>().join(",")),
            Arg::Obj(v) => format!(
                "({{{}}})",
                v.iter()
                    .take(8)
                    .map(|(k, a)| format!("{}: {}", serde_json::to_string(k).unwrap_or_default(), a.js(depth + 1)))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
        }
    }
}
