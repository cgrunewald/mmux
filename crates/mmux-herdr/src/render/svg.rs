//! SVG subset (CONTRACTS decision 6): our own parser, no usvg/resvg.
//!
//! Supported: `svg` (viewBox, width, height), `g`, `path` (all commands incl. arcs, converted to cubics),
//! `rect` (rx/ry), `circle`, `ellipse`, `line`, `polyline`, `polygon`; presentation attributes and `style="…"`
//! for `fill`, `stroke`, `stroke-width`, `opacity`, `fill-opacity`, `stroke-opacity`, `fill-rule`; `transform`
//! (matrix/translate/scale/rotate/skewX/skewY) composed down the tree. `url(#id)` paints use the referenced
//! gradient's first stop color. Skipped: `defs` contents other than gradient stops, `text`, `image`, `use`,
//! `clipPath`, `mask`, `symbol`, `pattern`, `style` sheets, `class`.
//!
//! Output: every shape as absolute path commands in viewBox space. `currentColor` becomes opaque black: the
//! renderer always tints svgs with the text color (an svg is a mask), so only coverage and alpha matter.
//!
//! [`SvgCache`] keys parsed files by (path, mtime, len), so an edited asset is re-read on the next build.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::types::{Rect, Rgba};

/// A parsed SVG: every shape flattened to absolute-coordinate path commands in viewBox space.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SvgPaths {
    pub view_box: Rect,
    pub paths: Vec<SvgPath>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SvgPath {
    pub cmds: Vec<PathCmd>,
    /// `None` = no fill. With a display-item tint, the tint replaces every color (svg is a mask).
    pub fill: Option<Rgba>,
    /// `even-odd` fill rule when true, else non-zero.
    pub even_odd: bool,
    /// (width, color)
    pub stroke: Option<(f32, Rgba)>,
    pub opacity: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathCmd {
    MoveTo(f32, f32),
    LineTo(f32, f32),
    QuadTo(f32, f32, f32, f32),
    CubicTo(f32, f32, f32, f32, f32, f32),
    Close,
}

/// Why a file is not a usable svg.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SvgError {
    #[error("not an svg: no <svg> root element")]
    NoRoot,
    #[error("malformed xml at byte {0}")]
    Xml(usize),
}

impl SvgPaths {
    /// Intrinsic size: the root's `width`/`height`, else the viewBox size.
    pub fn intrinsic(&self) -> (f32, f32) {
        (self.view_box.w, self.view_box.h)
    }
}

// ------------------------------------------------------------------------------------------------ cache

/// (mtime, len, parse result) of one file.
type CacheEntry = (Option<SystemTime>, u64, Result<Arc<SvgPaths>, String>);

/// Parsed svg files keyed by path; re-parsed when (mtime, len) changes.
#[derive(Default)]
pub struct SvgCache {
    map: HashMap<PathBuf, CacheEntry>,
}

impl SvgCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// The parsed svg at `path`. `Err` = unreadable or unparsable (message for a Diag).
    pub fn get(&mut self, path: &Path) -> Result<Arc<SvgPaths>, String> {
        let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let (mtime, len) = (meta.modified().ok(), meta.len());
        if let Some((m, l, r)) = self.map.get(path) {
            if *m == mtime && *l == len {
                return r.clone();
            }
        }
        let r = std::fs::read_to_string(path)
            .map_err(|e| format!("{}: {e}", path.display()))
            .and_then(|s| {
                parse(&s)
                    .map(Arc::new)
                    .map_err(|e| format!("{}: {e}", path.display()))
            });
        self.map.insert(path.to_path_buf(), (mtime, len, r.clone()));
        r
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

// ------------------------------------------------------------------------------------------------ xml

#[derive(Debug)]
enum Tok<'a> {
    Open {
        name: &'a str,
        attrs: Vec<(&'a str, String)>,
        empty: bool,
    },
    Close(&'a str),
}

/// A tiny XML tokenizer: tags and attributes only (text, comments, PIs, doctype, CDATA skipped).
fn tokenize(s: &str) -> Result<Vec<Tok<'_>>, SvgError> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        let rest = &s[i..];
        if rest.starts_with("<!--") {
            i += rest.find("-->").ok_or(SvgError::Xml(i))? + 3;
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            i += rest.find("]]>").ok_or(SvgError::Xml(i))? + 3;
            continue;
        }
        if rest.starts_with("<?") || rest.starts_with("<!") {
            i += rest.find('>').ok_or(SvgError::Xml(i))? + 1;
            continue;
        }
        if rest.starts_with("</") {
            let end = rest.find('>').ok_or(SvgError::Xml(i))?;
            out.push(Tok::Close(rest[2..end].trim()));
            i += end + 1;
            continue;
        }
        // open tag
        let mut j = i + 1;
        while j < b.len() && !b[j].is_ascii_whitespace() && b[j] != b'>' && b[j] != b'/' {
            j += 1;
        }
        let name = &s[i + 1..j];
        if name.is_empty() {
            return Err(SvgError::Xml(i));
        }
        let mut attrs = Vec::new();
        let mut empty = false;
        loop {
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j >= b.len() {
                return Err(SvgError::Xml(i));
            }
            if b[j] == b'>' {
                j += 1;
                break;
            }
            if b[j] == b'/' {
                empty = true;
                j += 1;
                continue;
            }
            let ks = j;
            while j < b.len() && b[j] != b'=' && !b[j].is_ascii_whitespace() && b[j] != b'>' {
                j += 1;
            }
            let key = &s[ks..j];
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < b.len() && b[j] == b'=' {
                j += 1;
                while j < b.len() && b[j].is_ascii_whitespace() {
                    j += 1;
                }
                let q = *b.get(j).ok_or(SvgError::Xml(j))?;
                if q != b'"' && q != b'\'' {
                    return Err(SvgError::Xml(j));
                }
                let vs = j + 1;
                let ve = s[vs..].find(q as char).ok_or(SvgError::Xml(j))? + vs;
                attrs.push((key, unescape(&s[vs..ve])));
                j = ve + 1;
            } else if !key.is_empty() {
                attrs.push((key, String::new()));
            }
        }
        out.push(Tok::Open { name, attrs, empty });
        i = j;
    }
    Ok(out)
}

fn unescape(v: &str) -> String {
    if !v.contains('&') {
        return v.to_string();
    }
    v.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

// ------------------------------------------------------------------------------------------------ geometry

/// Affine matrix `[a b c d e f]`: x' = a·x + c·y + e, y' = b·x + d·y + f.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Mat([f32; 6]);

impl Mat {
    const ID: Mat = Mat([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    fn mul(self, o: Mat) -> Mat {
        let [a, b, c, d, e, f] = self.0;
        let [a2, b2, c2, d2, e2, f2] = o.0;
        Mat([
            a * a2 + c * b2,
            b * a2 + d * b2,
            a * c2 + c * d2,
            b * c2 + d * d2,
            a * e2 + c * f2 + e,
            b * e2 + d * f2 + f,
        ])
    }
    fn apply(&self, x: f32, y: f32) -> (f32, f32) {
        let [a, b, c, d, e, f] = self.0;
        (a * x + c * y + e, b * x + d * y + f)
    }
    fn scale(&self) -> f32 {
        let [a, b, c, d, _, _] = self.0;
        (a * d - b * c).abs().sqrt()
    }
}

fn numbers(s: &str) -> Vec<f32> {
    let mut p = NumParser::new(s);
    let mut v = Vec::new();
    while let Some(n) = p.number() {
        v.push(n);
    }
    v
}

fn parse_transform(s: &str) -> Mat {
    let mut m = Mat::ID;
    let mut rest = s;
    while let Some(open) = rest.find('(') {
        let name = rest[..open]
            .trim()
            .trim_start_matches(',')
            .trim()
            .to_ascii_lowercase();
        let Some(close) = rest[open..].find(')') else {
            break;
        };
        let args = numbers(&rest[open + 1..open + close]);
        let a = |i: usize| args.get(i).copied().unwrap_or(0.0);
        let t = match name.as_str() {
            "matrix" if args.len() >= 6 => Mat([a(0), a(1), a(2), a(3), a(4), a(5)]),
            "translate" => Mat([1.0, 0.0, 0.0, 1.0, a(0), a(1)]),
            "scale" => {
                let sx = args.first().copied().unwrap_or(1.0);
                let sy = args.get(1).copied().unwrap_or(sx);
                Mat([sx, 0.0, 0.0, sy, 0.0, 0.0])
            }
            "rotate" => {
                let (sn, cs) = a(0).to_radians().sin_cos();
                let r = Mat([cs, sn, -sn, cs, 0.0, 0.0]);
                if args.len() >= 3 {
                    let (cx, cy) = (a(1), a(2));
                    Mat([1.0, 0.0, 0.0, 1.0, cx, cy])
                        .mul(r)
                        .mul(Mat([1.0, 0.0, 0.0, 1.0, -cx, -cy]))
                } else {
                    r
                }
            }
            "skewx" => Mat([1.0, 0.0, a(0).to_radians().tan(), 1.0, 0.0, 0.0]),
            "skewy" => Mat([1.0, a(0).to_radians().tan(), 0.0, 1.0, 0.0, 0.0]),
            _ => Mat::ID,
        };
        m = m.mul(t);
        rest = &rest[open + close + 1..];
    }
    m
}

// ------------------------------------------------------------------------------------------------ path data

struct NumParser<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> NumParser<'a> {
    fn new(s: &'a str) -> Self {
        NumParser {
            b: s.as_bytes(),
            i: 0,
        }
    }
    fn skip_sep(&mut self) {
        while self.i < self.b.len()
            && (self.b[self.i].is_ascii_whitespace() || self.b[self.i] == b',')
        {
            self.i += 1;
        }
    }
    fn peek(&mut self) -> Option<u8> {
        self.skip_sep();
        self.b.get(self.i).copied()
    }
    /// One number (`-1.5e3`, `.5`, `1.` …). Stops before a second `.` so `1.5.5` is two numbers.
    fn number(&mut self) -> Option<f32> {
        self.skip_sep();
        let start = self.i;
        let b = self.b;
        let mut j = self.i;
        if j < b.len() && (b[j] == b'-' || b[j] == b'+') {
            j += 1;
        }
        let mut digits = false;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
            digits = true;
        }
        if j < b.len() && b[j] == b'.' {
            j += 1;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
                digits = true;
            }
        }
        if !digits {
            return None;
        }
        if j < b.len() && (b[j] == b'e' || b[j] == b'E') {
            let mut k = j + 1;
            if k < b.len() && (b[k] == b'-' || b[k] == b'+') {
                k += 1;
            }
            if k < b.len() && b[k].is_ascii_digit() {
                while k < b.len() && b[k].is_ascii_digit() {
                    k += 1;
                }
                j = k;
            }
        }
        self.i = j;
        std::str::from_utf8(&b[start..j]).ok()?.parse().ok()
    }
    /// An arc flag: a single `0` or `1` (may be packed without separators: `a1 1 0 011 1`).
    fn flag(&mut self) -> Option<bool> {
        match self.peek()? {
            b'0' => {
                self.i += 1;
                Some(false)
            }
            b'1' => {
                self.i += 1;
                Some(true)
            }
            _ => None,
        }
    }
}

/// Path builder in user space with the current transform applied on output.
struct Pen {
    m: Mat,
    out: Vec<PathCmd>,
}

impl Pen {
    fn mv(&mut self, x: f32, y: f32) {
        let (x, y) = self.m.apply(x, y);
        self.out.push(PathCmd::MoveTo(x, y));
    }
    fn ln(&mut self, x: f32, y: f32) {
        let (x, y) = self.m.apply(x, y);
        self.out.push(PathCmd::LineTo(x, y));
    }
    fn quad(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (x1, y1) = self.m.apply(x1, y1);
        let (x, y) = self.m.apply(x, y);
        self.out.push(PathCmd::QuadTo(x1, y1, x, y));
    }
    fn cubic(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let (x1, y1) = self.m.apply(x1, y1);
        let (x2, y2) = self.m.apply(x2, y2);
        let (x, y) = self.m.apply(x, y);
        self.out.push(PathCmd::CubicTo(x1, y1, x2, y2, x, y));
    }
    fn close(&mut self) {
        self.out.push(PathCmd::Close);
    }

    /// Endpoint-parameterized elliptical arc (SVG 1.1 F.6) as ≤ 90° cubic segments.
    #[allow(clippy::too_many_arguments)]
    fn arc(
        &mut self,
        x0: f32,
        y0: f32,
        rx: f32,
        ry: f32,
        phi_deg: f32,
        large: bool,
        sweep: bool,
        x: f32,
        y: f32,
    ) {
        if (x0 - x).abs() < 1e-6 && (y0 - y).abs() < 1e-6 {
            return;
        }
        let (mut rx, mut ry) = (rx.abs() as f64, ry.abs() as f64);
        if rx == 0.0 || ry == 0.0 {
            self.ln(x, y);
            return;
        }
        let (x0d, y0d, xd, yd) = (x0 as f64, y0 as f64, x as f64, y as f64);
        let phi = (phi_deg as f64).to_radians();
        let (sp, cp) = phi.sin_cos();
        let dx2 = (x0d - xd) / 2.0;
        let dy2 = (y0d - yd) / 2.0;
        let x1p = cp * dx2 + sp * dy2;
        let y1p = -sp * dx2 + cp * dy2;
        let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
        if lambda > 1.0 {
            let s = lambda.sqrt();
            rx *= s;
            ry *= s;
        }
        let num = rx * rx * ry * ry - rx * rx * y1p * y1p - ry * ry * x1p * x1p;
        let den = rx * rx * y1p * y1p + ry * ry * x1p * x1p;
        let mut coef = if den == 0.0 {
            0.0
        } else {
            (num / den).max(0.0).sqrt()
        };
        if large == sweep {
            coef = -coef;
        }
        let cxp = coef * rx * y1p / ry;
        let cyp = -coef * ry * x1p / rx;
        let cx = cp * cxp - sp * cyp + (x0d + xd) / 2.0;
        let cy = sp * cxp + cp * cyp + (y0d + yd) / 2.0;
        let ang = |ux: f64, uy: f64, vx: f64, vy: f64| {
            let dot = ux * vx + uy * vy;
            let len = (ux * ux + uy * uy).sqrt() * (vx * vx + vy * vy).sqrt();
            let a = (dot / len).clamp(-1.0, 1.0).acos();
            if ux * vy - uy * vx < 0.0 {
                -a
            } else {
                a
            }
        };
        let ux = (x1p - cxp) / rx;
        let uy = (y1p - cyp) / ry;
        let vx = (-x1p - cxp) / rx;
        let vy = (-y1p - cyp) / ry;
        let theta1 = ang(1.0, 0.0, ux, uy);
        let mut dtheta = ang(ux, uy, vx, vy);
        let tau = std::f64::consts::TAU;
        if !sweep && dtheta > 0.0 {
            dtheta -= tau;
        } else if sweep && dtheta < 0.0 {
            dtheta += tau;
        }
        let segs = (dtheta.abs() / (std::f64::consts::FRAC_PI_2) - 1e-9)
            .ceil()
            .max(1.0) as usize;
        let delta = dtheta / segs as f64;
        let t = 4.0 / 3.0 * (delta / 4.0).tan();
        let point = |th: f64| {
            let (s, c) = th.sin_cos();
            (
                cx + rx * c * cp - ry * s * sp,
                cy + rx * c * sp + ry * s * cp,
            )
        };
        let deriv = |th: f64| {
            let (s, c) = th.sin_cos();
            (-rx * s * cp - ry * c * sp, -rx * s * sp + ry * c * cp)
        };
        let mut th = theta1;
        for k in 0..segs {
            let th2 = th + delta;
            let (p1x, p1y) = point(th);
            let (d1x, d1y) = deriv(th);
            let (p2x, p2y) = if k + 1 == segs { (xd, yd) } else { point(th2) };
            let (d2x, d2y) = deriv(th2);
            self.cubic(
                (p1x + t * d1x) as f32,
                (p1y + t * d1y) as f32,
                (p2x - t * d2x) as f32,
                (p2y - t * d2y) as f32,
                p2x as f32,
                p2y as f32,
            );
            th = th2;
        }
    }
}

/// Parses SVG path data into `pen`. Stops quietly at the first malformed token (as browsers do).
fn path_data(d: &str, pen: &mut Pen) {
    let mut p = NumParser::new(d);
    let (mut cx, mut cy) = (0.0f32, 0.0f32);
    let (mut sx, mut sy) = (0.0f32, 0.0f32);
    // last control point of the previous C/S (cubic) or Q/T (quad), for reflection
    let mut last_c: Option<(f32, f32)> = None;
    let mut last_q: Option<(f32, f32)> = None;
    let mut cmd = 0u8;
    while let Some(c) = p.peek() {
        if c.is_ascii_alphabetic() {
            cmd = c;
            p.i += 1;
            if cmd == b'z' || cmd == b'Z' {
                pen.close();
                cx = sx;
                cy = sy;
                last_c = None;
                last_q = None;
                continue;
            }
        } else if cmd == 0 {
            break;
        }
        let rel = cmd.is_ascii_lowercase();
        let (ox, oy) = if rel { (cx, cy) } else { (0.0, 0.0) };
        macro_rules! n {
            () => {
                match p.number() {
                    Some(v) => v,
                    None => break,
                }
            };
        }
        let mut was_c = false;
        let mut was_q = false;
        match cmd.to_ascii_uppercase() {
            b'M' => {
                let (x, y) = (n!() + ox, n!() + oy);
                pen.mv(x, y);
                cx = x;
                cy = y;
                sx = x;
                sy = y;
                // further pairs are implicit line-tos
                cmd = if rel { b'l' } else { b'L' };
            }
            b'L' => {
                let (x, y) = (n!() + ox, n!() + oy);
                pen.ln(x, y);
                cx = x;
                cy = y;
            }
            b'H' => {
                let x = n!() + ox;
                pen.ln(x, cy);
                cx = x;
            }
            b'V' => {
                let y = n!() + oy;
                pen.ln(cx, y);
                cy = y;
            }
            b'C' => {
                let (x1, y1, x2, y2, x, y) = (
                    n!() + ox,
                    n!() + oy,
                    n!() + ox,
                    n!() + oy,
                    n!() + ox,
                    n!() + oy,
                );
                pen.cubic(x1, y1, x2, y2, x, y);
                last_c = Some((x2, y2));
                was_c = true;
                cx = x;
                cy = y;
            }
            b'S' => {
                let (x2, y2, x, y) = (n!() + ox, n!() + oy, n!() + ox, n!() + oy);
                let (x1, y1) = match last_c {
                    Some((lx, ly)) => (2.0 * cx - lx, 2.0 * cy - ly),
                    None => (cx, cy),
                };
                pen.cubic(x1, y1, x2, y2, x, y);
                last_c = Some((x2, y2));
                was_c = true;
                cx = x;
                cy = y;
            }
            b'Q' => {
                let (x1, y1, x, y) = (n!() + ox, n!() + oy, n!() + ox, n!() + oy);
                pen.quad(x1, y1, x, y);
                last_q = Some((x1, y1));
                was_q = true;
                cx = x;
                cy = y;
            }
            b'T' => {
                let (x, y) = (n!() + ox, n!() + oy);
                let (x1, y1) = match last_q {
                    Some((lx, ly)) => (2.0 * cx - lx, 2.0 * cy - ly),
                    None => (cx, cy),
                };
                pen.quad(x1, y1, x, y);
                last_q = Some((x1, y1));
                was_q = true;
                cx = x;
                cy = y;
            }
            b'A' => {
                let (rx, ry, rot) = (n!(), n!(), n!());
                let Some(large) = p.flag() else { break };
                let Some(sweep) = p.flag() else { break };
                let (x, y) = (n!() + ox, n!() + oy);
                pen.arc(cx, cy, rx, ry, rot, large, sweep, x, y);
                cx = x;
                cy = y;
            }
            _ => break,
        }
        if !was_c {
            last_c = None;
        }
        if !was_q {
            last_q = None;
        }
    }
}

// ------------------------------------------------------------------------------------------------ paint

#[derive(Debug, Clone, Copy, PartialEq)]
enum PaintSpec {
    None,
    Color(Rgba),
    Url,
}

#[derive(Debug, Clone)]
struct Inherit {
    fill: PaintSpec,
    fill_url: Option<String>,
    stroke: PaintSpec,
    stroke_url: Option<String>,
    stroke_width: f32,
    fill_opacity: f32,
    stroke_opacity: f32,
    even_odd: bool,
    /// group opacity (multiplied down)
    opacity: f32,
    m: Mat,
}

impl Default for Inherit {
    fn default() -> Self {
        Inherit {
            fill: PaintSpec::Color(Rgba::BLACK),
            fill_url: None,
            stroke: PaintSpec::None,
            stroke_url: None,
            stroke_width: 1.0,
            fill_opacity: 1.0,
            stroke_opacity: 1.0,
            even_odd: false,
            opacity: 1.0,
            m: Mat::ID,
        }
    }
}

/// `#hex`, `rgb()/rgba()`, a few names, `currentColor` (→ black: svgs are tinted), `none`, `url(#id)`.
fn color(v: &str) -> Option<(PaintSpec, Option<String>)> {
    let v = v.trim();
    let lc = v.to_ascii_lowercase();
    if lc == "none" || lc == "transparent" {
        return Some((PaintSpec::None, None));
    }
    if lc == "currentcolor" {
        return Some((PaintSpec::Color(Rgba::BLACK), None));
    }
    if let Some(rest) = lc.strip_prefix("url(") {
        let id = rest
            .trim_end_matches(')')
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .trim_start_matches('#')
            .to_string();
        return Some((PaintSpec::Url, Some(id)));
    }
    if v.starts_with('#') {
        return Rgba::parse(v).ok().map(|c| (PaintSpec::Color(c), None));
    }
    if lc.starts_with("rgb") {
        let open = lc.find('(')?;
        let inner = lc[open + 1..].trim_end_matches(')');
        let parts: Vec<&str> = inner
            .split([',', ' ', '/'])
            .filter(|s| !s.is_empty())
            .collect();
        let ch = |s: &str| -> Option<u8> {
            if let Some(p) = s.strip_suffix('%') {
                Some((p.parse::<f32>().ok()? * 2.55).round().clamp(0.0, 255.0) as u8)
            } else {
                Some(s.parse::<f32>().ok()?.round().clamp(0.0, 255.0) as u8)
            }
        };
        let a = match parts.get(3) {
            Some(s) => {
                let f = match s.strip_suffix('%') {
                    Some(p) => p.parse::<f32>().ok()? / 100.0,
                    None => s.parse::<f32>().ok()?,
                };
                (f.clamp(0.0, 1.0) * 255.0).round() as u8
            }
            None => 255,
        };
        return Some((
            PaintSpec::Color(Rgba(
                ch(parts.first()?)?,
                ch(parts.get(1)?)?,
                ch(parts.get(2)?)?,
                a,
            )),
            None,
        ));
    }
    let named = match lc.as_str() {
        "black" => Rgba(0, 0, 0, 255),
        "white" => Rgba(255, 255, 255, 255),
        "red" => Rgba(255, 0, 0, 255),
        "green" => Rgba(0, 128, 0, 255),
        "blue" => Rgba(0, 0, 255, 255),
        "yellow" => Rgba(255, 255, 0, 255),
        "orange" => Rgba(255, 165, 0, 255),
        "gray" | "grey" => Rgba(128, 128, 128, 255),
        "silver" => Rgba(192, 192, 192, 255),
        _ => return None,
    };
    Some((PaintSpec::Color(named), None))
}

fn len(v: &str, rel: f32) -> Option<f32> {
    let v = v.trim();
    if let Some(p) = v.strip_suffix('%') {
        return p.trim().parse::<f32>().ok().map(|p| p / 100.0 * rel);
    }
    let v = v.trim_end_matches("px");
    let mut np = NumParser::new(v);
    np.number()
}

fn opacity_val(v: &str) -> Option<f32> {
    let v = v.trim();
    let f = match v.strip_suffix('%') {
        Some(p) => p.trim().parse::<f32>().ok()? / 100.0,
        None => v.parse::<f32>().ok()?,
    };
    Some(f.clamp(0.0, 1.0))
}

/// Applies presentation attributes (and `style="…"` declarations, which win) to `st`.
fn apply_presentation(attrs: &[(&str, String)], st: &mut Inherit) {
    let mut decls: Vec<(String, String)> = attrs
        .iter()
        .filter(|(k, _)| *k != "style")
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    if let Some((_, style)) = attrs.iter().find(|(k, _)| *k == "style") {
        for d in style.split(';') {
            if let Some((k, v)) = d.split_once(':') {
                decls.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
    }
    for (k, v) in decls {
        match k.as_str() {
            "fill" => {
                if let Some((p, url)) = color(&v) {
                    st.fill = p;
                    st.fill_url = url;
                }
            }
            "stroke" => {
                if let Some((p, url)) = color(&v) {
                    st.stroke = p;
                    st.stroke_url = url;
                }
            }
            "stroke-width" => {
                if let Some(w) = len(&v, 1.0) {
                    st.stroke_width = w.max(0.0);
                }
            }
            "fill-opacity" => {
                if let Some(o) = opacity_val(&v) {
                    st.fill_opacity = o;
                }
            }
            "stroke-opacity" => {
                if let Some(o) = opacity_val(&v) {
                    st.stroke_opacity = o;
                }
            }
            "fill-rule" => st.even_odd = v.trim() == "evenodd",
            "opacity" => {
                if let Some(o) = opacity_val(&v) {
                    st.opacity *= o;
                }
            }
            _ => {}
        }
    }
}

/// Elements whose subtree we skip entirely.
const SKIP: &[&str] = &[
    "defs",
    "text",
    "clipPath",
    "mask",
    "symbol",
    "pattern",
    "style",
    "title",
    "desc",
    "metadata",
    "image",
    "use",
    "foreignObject",
    "marker",
    "filter",
    "script",
    "tspan",
];

/// Parses an svg document.
pub fn parse(src: &str) -> Result<SvgPaths, SvgError> {
    let toks = tokenize(src)?;
    // Pass 1: gradient first-stop colors for url(#id).
    let mut gradients: HashMap<String, Rgba> = HashMap::new();
    {
        let mut current: Option<String> = None;
        for t in &toks {
            match t {
                Tok::Open { name, attrs, empty } if name.ends_with("Gradient") => {
                    let id = attrs
                        .iter()
                        .find(|(k, _)| *k == "id")
                        .map(|(_, v)| v.clone());
                    if !*empty {
                        current = id;
                    }
                }
                Tok::Open { name, attrs, .. } if *name == "stop" => {
                    if let Some(id) = &current {
                        if gradients.contains_key(id) {
                            continue;
                        }
                        let mut c = Rgba::BLACK;
                        let mut op = 1.0;
                        let mut style_pairs: Vec<(String, String)> = attrs
                            .iter()
                            .map(|(k, v)| (k.to_string(), v.clone()))
                            .collect();
                        if let Some((_, s)) = attrs.iter().find(|(k, _)| *k == "style") {
                            for d in s.split(';') {
                                if let Some((k, v)) = d.split_once(':') {
                                    style_pairs.push((k.trim().into(), v.trim().into()));
                                }
                            }
                        }
                        for (k, v) in style_pairs {
                            match k.as_str() {
                                "stop-color" => {
                                    if let Some((PaintSpec::Color(cc), _)) = color(&v) {
                                        c = cc;
                                    }
                                }
                                "stop-opacity" => op = opacity_val(&v).unwrap_or(1.0),
                                _ => {}
                            }
                        }
                        gradients.insert(id.clone(), c.with_alpha_mul(op));
                    }
                }
                Tok::Close(name) if name.ends_with("Gradient") => current = None,
                _ => {}
            }
        }
    }

    let mut out = SvgPaths::default();
    let mut found_root = false;
    let mut stack: Vec<Inherit> = Vec::new();
    let mut skip_depth = 0usize;
    let mut vb_size = (100.0f32, 100.0f32);
    for t in &toks {
        match t {
            Tok::Close(_) => {
                if skip_depth > 0 {
                    skip_depth -= 1;
                } else {
                    stack.pop();
                }
            }
            Tok::Open { name, attrs, empty } => {
                if skip_depth > 0 {
                    if !*empty {
                        skip_depth += 1;
                    }
                    continue;
                }
                let local = name.rsplit(':').next().unwrap_or(name);
                if SKIP.contains(&local) || local.ends_with("Gradient") {
                    if !*empty {
                        skip_depth = 1;
                    }
                    continue;
                }
                let get = |k: &str| attrs.iter().find(|(a, _)| *a == k).map(|(_, v)| v.as_str());
                let mut st = stack.last().cloned().unwrap_or_default();
                if local == "svg" && !found_root {
                    found_root = true;
                    let w = get("width").and_then(|v| len(v, 0.0)).filter(|v| *v > 0.0);
                    let h = get("height").and_then(|v| len(v, 0.0)).filter(|v| *v > 0.0);
                    let vb = get("viewBox")
                        .map(numbers)
                        .filter(|v| v.len() == 4 && v[2] > 0.0 && v[3] > 0.0);
                    out.view_box = match (&vb, w, h) {
                        (Some(v), _, _) => Rect::new(v[0], v[1], v[2], v[3]),
                        (None, Some(w), Some(h)) => Rect::new(0.0, 0.0, w, h),
                        (None, Some(w), None) => Rect::new(0.0, 0.0, w, 150.0),
                        (None, None, Some(h)) => Rect::new(0.0, 0.0, 300.0, h),
                        (None, None, None) => Rect::new(0.0, 0.0, 300.0, 150.0),
                    };
                    vb_size = (out.view_box.w, out.view_box.h);
                }
                if !found_root {
                    if !*empty {
                        skip_depth = 1;
                    }
                    continue;
                }
                if let Some(tf) = get("transform") {
                    st.m = st.m.mul(parse_transform(tf));
                }
                apply_presentation(attrs, &mut st);
                let mut pen = Pen {
                    m: st.m,
                    out: Vec::new(),
                };
                let num = |k: &str, rel: f32| get(k).and_then(|v| len(v, rel)).unwrap_or(0.0);
                let (vw, vh) = vb_size;
                let shape = match local {
                    "path" => {
                        if let Some(d) = get("d") {
                            path_data(d, &mut pen);
                        }
                        true
                    }
                    "rect" => {
                        let (x, y, w, h) = (
                            num("x", vw),
                            num("y", vh),
                            num("width", vw),
                            num("height", vh),
                        );
                        if w > 0.0 && h > 0.0 {
                            let rx0 = get("rx").and_then(|v| len(v, vw));
                            let ry0 = get("ry").and_then(|v| len(v, vh));
                            let (rx, ry) = match (rx0, ry0) {
                                (Some(a), Some(b)) => (a, b),
                                (Some(a), None) => (a, a),
                                (None, Some(b)) => (b, b),
                                (None, None) => (0.0, 0.0),
                            };
                            let (rx, ry) = (rx.clamp(0.0, w / 2.0), ry.clamp(0.0, h / 2.0));
                            if rx > 0.0 && ry > 0.0 {
                                pen.mv(x + rx, y);
                                pen.ln(x + w - rx, y);
                                pen.arc(x + w - rx, y, rx, ry, 0.0, false, true, x + w, y + ry);
                                pen.ln(x + w, y + h - ry);
                                pen.arc(
                                    x + w,
                                    y + h - ry,
                                    rx,
                                    ry,
                                    0.0,
                                    false,
                                    true,
                                    x + w - rx,
                                    y + h,
                                );
                                pen.ln(x + rx, y + h);
                                pen.arc(x + rx, y + h, rx, ry, 0.0, false, true, x, y + h - ry);
                                pen.ln(x, y + ry);
                                pen.arc(x, y + ry, rx, ry, 0.0, false, true, x + rx, y);
                            } else {
                                pen.mv(x, y);
                                pen.ln(x + w, y);
                                pen.ln(x + w, y + h);
                                pen.ln(x, y + h);
                            }
                            pen.close();
                        }
                        true
                    }
                    "circle" | "ellipse" => {
                        let (cx, cy) = (num("cx", vw), num("cy", vh));
                        let (rx, ry) = if local == "circle" {
                            let r = num("r", (vw * vw + vh * vh).sqrt() / std::f32::consts::SQRT_2);
                            (r, r)
                        } else {
                            (num("rx", vw), num("ry", vh))
                        };
                        if rx > 0.0 && ry > 0.0 {
                            pen.mv(cx + rx, cy);
                            pen.arc(cx + rx, cy, rx, ry, 0.0, false, true, cx - rx, cy);
                            pen.arc(cx - rx, cy, rx, ry, 0.0, false, true, cx + rx, cy);
                            pen.close();
                        }
                        true
                    }
                    "line" => {
                        pen.mv(num("x1", vw), num("y1", vh));
                        pen.ln(num("x2", vw), num("y2", vh));
                        true
                    }
                    "polyline" | "polygon" => {
                        let pts = get("points").map(numbers).unwrap_or_default();
                        for (i, c) in pts.chunks_exact(2).enumerate() {
                            if i == 0 {
                                pen.mv(c[0], c[1]);
                            } else {
                                pen.ln(c[0], c[1]);
                            }
                        }
                        if local == "polygon" && pts.len() >= 4 {
                            pen.close();
                        }
                        true
                    }
                    _ => false,
                };
                if shape && !pen.out.is_empty() {
                    let resolve = |p: PaintSpec, url: &Option<String>, op: f32| match p {
                        PaintSpec::None => None,
                        PaintSpec::Color(c) => Some(c.with_alpha_mul(op)),
                        PaintSpec::Url => url
                            .as_ref()
                            .and_then(|id| gradients.get(id))
                            .map(|c| c.with_alpha_mul(op)),
                    };
                    let is_line = local == "line" || local == "polyline";
                    let fill = if is_line && local == "line" {
                        None
                    } else {
                        resolve(st.fill, &st.fill_url, st.fill_opacity)
                    };
                    let stroke = resolve(st.stroke, &st.stroke_url, st.stroke_opacity)
                        .filter(|_| st.stroke_width > 0.0)
                        .map(|c| (st.stroke_width * st.m.scale(), c));
                    if fill.is_some() || stroke.is_some() {
                        out.paths.push(SvgPath {
                            cmds: pen.out,
                            fill,
                            even_odd: st.even_odd,
                            stroke,
                            opacity: st.opacity,
                        });
                    }
                }
                if !*empty {
                    stack.push(st);
                }
            }
        }
    }
    if !found_root {
        return Err(SvgError::NoRoot);
    }
    Ok(out)
}
