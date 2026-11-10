//! Nesting guard: refuse JS source nested deeper than the parser's native stack can take.
//!
//! Boa's parser, bytecompiler and AST visitors recurse once per syntactic nesting level, and a level is
//! expensive: one `(` costs ~29 KiB of native stack in release builds (a unary operator ~2.5 KiB, a binary one
//! ~0.25 KiB). A 2 MiB thread overflowed at ~60 nested parentheses, and a stack overflow aborts the whole
//! process (the mmux app, `mmux js`, the herdr engine). There is no recursion limit in the parser, so every
//! place that hands source to Boa first asks [`check`].
//!
//! The estimate comes from a small lexer (strings, template literals, comments and regular expression literals
//! are skipped, so brackets inside them do not count) and is a cost in ~KiB of release-build stack along the
//! deepest path: [`BRACKET`] per open bracket, [`UNARY`] per prefix/assignment-style operator and [`BINARY`] per
//! binary operator of the expression chain inside the innermost bracket (`,` and `;` end a chain).
//! [`MAX_COST`] keeps a parse well inside an 8 MiB stack; the threads that parse user code run on a larger one.

/// Cost of one open bracket (`(`, `[`, `{`, `${`).
pub const BRACKET: u32 = 32;
/// Cost of a prefix or right-associative operator (`!`, `typeof`, `=`, `?`, `=>`, `if`, …).
pub const UNARY: u32 = 3;
/// Cost of a binary operator (`+`, `&&`, `.`, …).
pub const BINARY: u32 = 1;
/// Largest accepted cost (128 nested brackets, or a few thousand chained operators).
pub const MAX_COST: u32 = 4096;

/// `Err(message)` when `src` nests deeper than [`MAX_COST`] allows.
pub fn check(src: &str) -> Result<(), String> {
    let c = cost(src);
    if c > MAX_COST {
        return Err(format!(
            "SyntaxError: the code is nested too deeply to run safely (nesting cost {c}, limit {MAX_COST}: about {} brackets inside each other)",
            MAX_COST / BRACKET
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Open {
    /// `(`: a call's or a function's list (`f(`), or a group (`(a, b)`, `if (`).
    Paren { list: bool, after_kw: bool },
    Bracket,
    /// `{`: an object literal (an expression) or a block / class / function body (statements).
    Brace { object: bool },
    /// `${` of a template literal: its `}` resumes the template text.
    TemplateExpr,
}

/// The last significant token (decides regex vs division, object vs block, call vs group).
#[derive(Clone, Copy, PartialEq)]
enum Last {
    /// File start, after `;` or a block's `}`.
    Stmt,
    /// An identifier, literal, string, regex, template, `]`, an object's `}`.
    Value,
    /// `)` of a call / group (division after it).
    Close,
    /// `)` of `if (…)` / `while (…)` / `for (…)` / `with (…)`: a statement follows.
    CloseKw,
    /// An operator, `(`, `[`, `,`, `:`, `?`: an expression follows.
    Op,
    /// `=>`: a body follows (`{` is a block).
    Arrow,
    /// An open brace of a block.
    OpenBlock,
    /// A keyword.
    Kw(&'static str),
}

const KEYWORDS: &[&str] = &[
    "return", "typeof", "instanceof", "in", "of", "new", "delete", "void", "throw", "case", "do", "else", "yield",
    "await", "if", "while", "for", "with", "switch", "catch", "try", "finally", "function", "class", "extends",
];
const REGEX_AFTER_KW: &[&str] = &[
    "return", "typeof", "instanceof", "in", "of", "new", "delete", "void", "throw", "case", "do", "else", "yield",
    "await", "extends",
];
const PAREN_KW: &[&str] = &["if", "while", "for", "with", "switch"];
const UNARY_KW: &[&str] = &["typeof", "void", "delete", "await", "new", "yield", "if", "else", "while", "for", "with", "do", "throw"];
/// After these a `{` opens a block.
const BLOCK_KW: &[&str] = &["else", "do", "try", "finally", "function", "class"];
/// These continue the statement before them (`} else if`), so the chain carries over.
const CARRY_KW: &[&str] = &["else", "catch", "finally"];

/// The estimated nesting cost of `src` (the maximum along any path).
pub fn cost(src: &str) -> u32 {
    let b = src.as_bytes();
    let mut i = 0;
    // (open kind, chain cost saved when it opened)
    let mut stack: Vec<(Open, u32)> = Vec::new();
    let mut depth_cost: u32 = 0; // sum of BRACKET + saved chains along the stack
    let mut chain: u32 = 0;
    // chain of the statement that just ended (`;` / block `}`), for `else` / `catch` / `finally`
    let mut before_stmt: u32 = 0;
    let mut max: u32 = 0;
    let mut last = Last::Stmt;
    let mut in_template = false; // scanning template text (after a backtick or a `${…}` closed)
    let note = |depth_cost: u32, chain: u32, max: &mut u32| {
        *max = (*max).max(depth_cost.saturating_add(chain));
    };
    let regex_ok = |last: Last| match last {
        Last::Stmt | Last::CloseKw | Last::Op | Last::Arrow | Last::OpenBlock => true,
        Last::Kw(k) => REGEX_AFTER_KW.contains(&k),
        Last::Value | Last::Close => false,
    };
    while i < b.len() {
        if in_template {
            // template text until a backtick or `${`
            match b[i] {
                b'\\' => i += 2,
                b'`' => {
                    in_template = false;
                    last = Last::Value;
                    i += 1;
                }
                b'$' if b.get(i + 1) == Some(&b'{') => {
                    stack.push((Open::TemplateExpr, chain));
                    depth_cost = depth_cost.saturating_add(BRACKET + chain);
                    chain = 0;
                    note(depth_cost, chain, &mut max);
                    in_template = false;
                    last = Last::Op;
                    i += 2;
                }
                _ => i += 1,
            }
            continue;
        }
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c => i += 1,
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                    i += 1;
                }
                i += 2;
            }
            b'/' if regex_ok(last) => {
                // regular expression literal: to the closing `/` outside a class, never past a line end
                i += 1;
                let mut class = false;
                while i < b.len() && b[i] != b'\n' && b[i] != b'\r' {
                    match b[i] {
                        b'\\' => i += 1,
                        b'[' => class = true,
                        b']' => class = false,
                        b'/' if !class => break,
                        _ => {}
                    }
                    i += 1;
                }
                i += 1;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$') {
                    i += 1;
                }
                last = Last::Value;
            }
            b'/' => {
                // division (`/` or `/=`)
                i += if b.get(i + 1) == Some(&b'=') { 2 } else { 1 };
                chain = chain.saturating_add(BINARY);
                note(depth_cost, chain, &mut max);
                last = Last::Op;
            }
            b'\'' | b'"' => {
                i += 1;
                while i < b.len() && b[i] != c && b[i] != b'\n' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i += 1;
                last = Last::Value;
            }
            b'`' => {
                in_template = true;
                i += 1;
            }
            b'(' | b'[' | b'{' => {
                let open = match c {
                    b'(' => Open::Paren {
                        list: matches!(last, Last::Value | Last::Close | Last::Kw("function" | "catch")),
                        after_kw: matches!(last, Last::Kw(k) if PAREN_KW.contains(&k)),
                    },
                    b'[' => Open::Bracket,
                    _ => Open::Brace {
                        object: match last {
                            Last::Stmt | Last::Close | Last::CloseKw | Last::Arrow | Last::OpenBlock | Last::Value => false,
                            Last::Kw(k) => !BLOCK_KW.contains(&k),
                            Last::Op => true,
                        },
                    },
                };
                stack.push((open, chain));
                depth_cost = depth_cost.saturating_add(BRACKET + chain);
                chain = 0;
                note(depth_cost, chain, &mut max);
                last = if open == (Open::Brace { object: false }) { Last::OpenBlock } else { Last::Op };
                i += 1;
            }
            b')' | b']' | b'}' => {
                i += 1;
                let Some((open, saved)) = stack.pop() else {
                    chain = 0;
                    last = Last::Value;
                    continue;
                };
                depth_cost = depth_cost.saturating_sub(BRACKET + saved);
                // a call / index / group is one more link of the expression around it
                chain = saved.saturating_add(BINARY);
                last = match open {
                    Open::Paren { after_kw: true, .. } => Last::CloseKw,
                    Open::Paren { .. } => Last::Close,
                    Open::Bracket | Open::Brace { object: true } => Last::Value,
                    Open::Brace { object: false } => {
                        // a block ends a statement
                        before_stmt = saved;
                        chain = 0;
                        Last::Stmt
                    }
                    Open::TemplateExpr => {
                        chain = saved;
                        in_template = true;
                        Last::Value
                    }
                };
                note(depth_cost, chain, &mut max);
            }
            b';' => {
                before_stmt = chain;
                chain = 0;
                last = Last::Stmt;
                i += 1;
            }
            b',' => {
                // a list separator (arguments, elements, properties) or the comma operator (`(a, b)`, `a, b;`)
                match stack.last() {
                    Some((Open::Paren { list: true, .. } | Open::Bracket | Open::Brace { object: true }, _)) => chain = 0,
                    _ => {
                        chain = chain.saturating_add(BINARY);
                        note(depth_cost, chain, &mut max);
                    }
                }
                last = Last::Op;
                i += 1;
            }
            c if c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c == b'\\' || c >= 0x80 => {
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$' || b[i] == b'\\' || b[i] >= 0x80) {
                    i += 1;
                }
                let word = std::str::from_utf8(&b[start..i]).unwrap_or("");
                if CARRY_KW.contains(&word) {
                    chain = chain.max(before_stmt);
                }
                if UNARY_KW.contains(&word) {
                    chain = chain.saturating_add(UNARY);
                    note(depth_cost, chain, &mut max);
                } else if word == "in" || word == "instanceof" || word == "of" {
                    chain = chain.saturating_add(BINARY);
                    note(depth_cost, chain, &mut max);
                }
                last = match KEYWORDS.iter().find(|k| **k == word) {
                    Some(k) => Last::Kw(k),
                    None => Last::Value,
                };
            }
            _ => {
                // punctuators: a run of operator characters
                let start = i;
                while i < b.len() && b"!%&*+-.:<=>?^|~".contains(&b[i]) {
                    i += 1;
                }
                if i == start {
                    i += 1; // anything else (`#`, `@`, a stray byte)
                    continue;
                }
                let op = &b[start..i];
                let unary_pos = !matches!(last, Last::Value | Last::Close);
                chain = chain.saturating_add(op_cost(op, unary_pos));
                note(depth_cost, chain, &mut max);
                last = if op.ends_with(b"=>") {
                    Last::Arrow
                } else if !unary_pos && (op.ends_with(b"++") || op.ends_with(b"--")) {
                    Last::Value // `x++ / 2` divides
                } else {
                    Last::Op
                };
            }
        }
    }
    max
}

/// Operators, longest first (greedy split of a run of operator characters).
const OPS: &[&str] = &[
    ">>>=", "...", "===", "!==", "**=", "<<=", ">>=", ">>>", "&&=", "||=", "??=", "=>", "==", "!=", "<=", ">=", "&&",
    "||", "??", "?.", "++", "--", "**", "<<", ">>", "+=", "-=", "*=", "%=", "&=", "|=", "^=",
];

/// Cost of a run of operator characters (`!!!x` is three unary operators, `a===b` one comparison).
fn op_cost(op: &[u8], unary_pos: bool) -> u32 {
    let mut w: u32 = 0;
    let mut unary = unary_pos;
    let mut k = 0;
    while k < op.len() {
        let rest = &op[k..];
        let tok: &[u8] = OPS.iter().map(|o| o.as_bytes()).find(|o| rest.starts_with(o)).unwrap_or(&rest[..1]);
        k += tok.len();
        let (cost, value_after) = match tok {
            b"." | b"?." => (BINARY, false),
            b":" => (0, false),
            b"++" | b"--" if !unary => (BINARY, true),
            b"!" | b"~" | b"?" | b"=>" | b"..." | b"++" | b"--" => (UNARY, false),
            b"+" | b"-" if unary => (UNARY, false),
            t if t.ends_with(b"=") && !matches!(t, b"==" | b"===" | b"!=" | b"!==" | b"<=" | b">=") => (UNARY, false),
            _ => (BINARY, false),
        };
        w = w.saturating_add(cost);
        unary = !value_after;
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_code_is_cheap() {
        assert!(cost("const a = [1, 2, 3].map((x) => x * 2); if (a) { f(a); }") < 200);
        assert!(check("return 1 + 2").is_ok());
    }

    #[test]
    fn deep_brackets_are_refused() {
        let s = format!("return {}1{}", "(".repeat(200), ")".repeat(200));
        assert!(check(&s).is_err());
        let s = format!("{}{}", "[".repeat(129), "]".repeat(129));
        assert!(check(&s).is_err());
        assert!(check(&format!("{}{}", "[".repeat(100), "]".repeat(100))).is_ok());
    }

    #[test]
    fn operator_chains_count() {
        assert!(check(&format!("return {}1", "!".repeat(2000))).is_err());
        assert!(check(&format!("return {}1", "!".repeat(500))).is_ok());
        assert!(check(&format!("return {}1", "1+".repeat(5000))).is_err());
        // a long list is not a chain
        assert!(check(&format!("return [{}1]", "1,".repeat(50_000))).is_ok());
    }

    #[test]
    fn brackets_in_strings_comments_and_regexes_do_not_count() {
        let p = "(".repeat(1000);
        assert!(check(&format!("const s = '{p}'; const t = \"{p}\"; // {p}\n/* {p} */ const r = /{p}/;")).is_ok());
        assert!(check(&format!("const s = `{p}`;")).is_ok());
        // but a template expression is code
        assert!(check(&format!("const s = `${{{p}1{}}}`;", ")".repeat(1000))).is_err());
    }

    #[test]
    fn left_deep_chains_count() {
        assert!(check(&"f()".repeat(5000)).is_err());
        assert!(check(&"a[0]".repeat(5000)).is_err());
        assert!(check(&format!("x = ({}1)", "1,".repeat(5000))).is_err());
        assert!(check(&format!("{}1;", "1,".repeat(5000))).is_err());
        // else-if chains nest, with or without braces
        assert!(check(&"if (a) b; else ".repeat(2000)).is_err());
        assert!(check(&"if (a) { b } else ".repeat(2000)).is_err());
    }

    #[test]
    fn long_flat_code_is_fine() {
        // statements, list elements, object properties and sequential ifs do not nest
        assert!(check(&"if (a) { b(); } else { c(); }\n".repeat(5000)).is_ok());
        assert!(check(&"function f() { return 1; }\n".repeat(5000)).is_ok());
        assert!(check(&format!("const o = {{{}}};", "a: [1, 2, {b: 3}],".repeat(5000))).is_ok());
        assert!(check(&format!("f({});", "x,".repeat(50_000))).is_ok());
        assert!(check(&"a.b(c).d(e);\n".repeat(5000)).is_ok());
    }

    #[test]
    fn division_is_not_a_regex() {
        // `a / (` … `/ b` must not hide the brackets between the slashes
        let s = format!("x = a / {}1{} / b", "(".repeat(200), ")".repeat(200));
        assert!(check(&s).is_err());
        let s = format!("x = (a) / {}1{} / b", "(".repeat(200), ")".repeat(200));
        assert!(check(&s).is_err());
    }
}
