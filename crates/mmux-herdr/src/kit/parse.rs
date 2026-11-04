//! Value parsing for gpui-kit style arguments (GK:36-68).
//!
//! - `Length = number | "Npx" | "Nrem" | "N%" | "auto"` (a bare number is px; rem = 16 px).
//! - `DefiniteLength` = `Length` without `"auto"`; `AbsoluteLength` = px or rem only.
//! - `Color` = `#rgb | #rrggbb | #rrggbbaa` ([`Rgba::parse`]).
//!
//! Pure string/number functions are the core; `*_js` wrappers read a Boa value. A wrong type is an error
//! (GK: `.p("auto")` and `.rounded("50%")` throw at run time); the builders turn it into a `TypeError`.

use boa_engine::{Context, JsResult, JsValue};

use crate::Rgba;

/// Pixels per rem (GPUI default rem size).
pub const REM_PX: f32 = 16.0;

/// A resolved length. rem is converted to px when parsed.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Length {
    Px(f32),
    /// 0..=100 (CSS percent, not a fraction).
    Percent(f32),
    #[default]
    Auto,
}

impl Length {
    pub const ZERO: Length = Length::Px(0.0);
    pub const FULL: Length = Length::Percent(100.0);

    /// The px value, if this is a px length.
    pub fn px(self) -> Option<f32> {
        match self {
            Length::Px(v) => Some(v),
            _ => None,
        }
    }

    /// `taffy` dimension (`size`, `flex_basis`).
    pub fn to_dimension(self) -> taffy::Dimension {
        match self {
            Length::Px(v) => taffy::Dimension::length(v),
            Length::Percent(p) => taffy::Dimension::percent(p / 100.0),
            Length::Auto => taffy::Dimension::auto(),
        }
    }

    /// `taffy` length-percentage-auto (inset, margin, min/max size).
    pub fn to_lpa(self) -> taffy::LengthPercentageAuto {
        match self {
            Length::Px(v) => taffy::LengthPercentageAuto::length(v),
            Length::Percent(p) => taffy::LengthPercentageAuto::percent(p / 100.0),
            Length::Auto => taffy::LengthPercentageAuto::auto(),
        }
    }

    /// `taffy` length-percentage (padding, gap); `Auto` becomes 0.
    pub fn to_lp(self) -> taffy::LengthPercentage {
        match self {
            Length::Px(v) => taffy::LengthPercentage::length(v),
            Length::Percent(p) => taffy::LengthPercentage::percent(p / 100.0),
            Length::Auto => taffy::LengthPercentage::length(0.0),
        }
    }
}

/// Which length type a method accepts (follows its GK signature).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LenKind {
    /// number | px | rem | % | auto
    Length,
    /// number | px | rem | %
    Definite,
    /// number | px | rem
    Absolute,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("invalid length {0:?}: expected a number, \"Npx\", \"Nrem\", \"N%\" or \"auto\"")]
    Length(String),
    #[error("{0:?} is not allowed here: this method takes {1}")]
    Kind(String, &'static str),
    #[error("invalid color {0:?}: expected #rgb, #rrggbb or #rrggbbaa")]
    Color(String),
    #[error("expected {0}, got {1}")]
    Type(&'static str, String),
}

fn kind_name(k: LenKind) -> &'static str {
    match k {
        LenKind::Length => "a length",
        LenKind::Definite => "a definite length (no \"auto\")",
        LenKind::Absolute => "an absolute length (px or rem)",
    }
}

/// A finite f32 from a JS number. NaN becomes 0 (computed layouts with empty data must not crash).
pub fn num(v: f64) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(f32::MIN as f64, f32::MAX as f64) as f32
    }
}

/// Parses a length string.
pub fn length_str(s: &str, kind: LenKind) -> Result<Length, ParseError> {
    let t = s.trim();
    let bad = || ParseError::Length(s.to_string());
    let l = if t == "auto" {
        Length::Auto
    } else if let Some(n) = t.strip_suffix("px") {
        Length::Px(n.trim().parse::<f32>().map_err(|_| bad())?)
    } else if let Some(n) = t.strip_suffix("rem") {
        Length::Px(n.trim().parse::<f32>().map_err(|_| bad())? * REM_PX)
    } else if let Some(n) = t.strip_suffix('%') {
        Length::Percent(n.trim().parse::<f32>().map_err(|_| bad())?)
    } else {
        Length::Px(t.parse::<f32>().map_err(|_| bad())?)
    };
    if !l_finite(l) {
        return Err(bad());
    }
    check_kind(l, kind, s)
}

fn l_finite(l: Length) -> bool {
    match l {
        Length::Px(v) | Length::Percent(v) => v.is_finite(),
        Length::Auto => true,
    }
}

fn check_kind(l: Length, kind: LenKind, raw: &str) -> Result<Length, ParseError> {
    let ok = match (kind, l) {
        (LenKind::Length, _) => true,
        (LenKind::Definite, Length::Auto) => false,
        (LenKind::Definite, _) => true,
        (LenKind::Absolute, Length::Px(_)) => true,
        (LenKind::Absolute, _) => false,
    };
    if ok {
        Ok(l)
    } else {
        Err(ParseError::Kind(raw.to_string(), kind_name(kind)))
    }
}

/// Parses a length from a JS number or string.
pub fn length_js(
    v: &JsValue,
    kind: LenKind,
    ctx: &mut Context,
) -> JsResult<Result<Length, ParseError>> {
    if let Some(n) = v.as_number() {
        return Ok(Ok(Length::Px(num(n))));
    }
    if let Some(s) = v.as_string() {
        return Ok(length_str(&s.to_std_string_escaped(), kind));
    }
    Ok(Err(ParseError::Type("a length", describe(v, ctx)?)))
}

/// An absolute length in px.
pub fn abs_px_js(v: &JsValue, ctx: &mut Context) -> JsResult<Result<f32, ParseError>> {
    Ok(length_js(v, LenKind::Absolute, ctx)?.map(|l| l.px().unwrap_or(0.0)))
}

/// Parses a `Color` string.
pub fn color_str(s: &str) -> Result<Rgba, ParseError> {
    Rgba::parse(s.trim()).map_err(|_| ParseError::Color(s.to_string()))
}

pub fn color_js(v: &JsValue, ctx: &mut Context) -> JsResult<Result<Rgba, ParseError>> {
    if let Some(s) = v.as_string() {
        return Ok(color_str(&s.to_std_string_escaped()));
    }
    Ok(Err(ParseError::Type(
        "a #rrggbb color string",
        describe(v, ctx)?,
    )))
}

pub fn number_js(v: &JsValue, ctx: &mut Context) -> JsResult<Result<f32, ParseError>> {
    if let Some(n) = v.as_number() {
        return Ok(Ok(num(n)));
    }
    if let Some(s) = v.as_string() {
        if let Ok(n) = s.to_std_string_escaped().trim().parse::<f64>() {
            return Ok(Ok(num(n)));
        }
    }
    Ok(Err(ParseError::Type("a number", describe(v, ctx)?)))
}

/// Short description of a value for error messages.
pub fn describe(v: &JsValue, ctx: &mut Context) -> JsResult<String> {
    Ok(if v.is_undefined() {
        "undefined".into()
    } else if v.is_null() {
        "null".into()
    } else if let Some(s) = v.as_string() {
        format!("{:?}", s.to_std_string_escaped())
    } else if v.is_object() {
        "an object".into()
    } else {
        v.to_string(ctx)?.to_std_string_escaped()
    })
}

/// Mouse buttons (GK:280).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

impl MouseButton {
    pub fn parse(s: &str) -> Option<MouseButton> {
        Some(match s {
            "left" => MouseButton::Left,
            "right" => MouseButton::Right,
            "middle" => MouseButton::Middle,
            "back" => MouseButton::Back,
            "forward" => MouseButton::Forward,
            _ => return None,
        })
    }
    /// The `Input::MouseDown.button` code: 0 left, 1 right, 2 middle, 3 back, 4 forward.
    pub fn code(self) -> u8 {
        self as u8
    }
}

/// Motion easing (GK gpui-shell `MotionEasing`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Easing {
    Linear,
    EaseIn,
    EaseOut,
    #[default]
    EaseInOut,
}

impl Easing {
    pub fn parse(s: &str) -> Option<Easing> {
        Some(match s {
            "linear" => Easing::Linear,
            "ease-in" => Easing::EaseIn,
            "ease-out" => Easing::EaseOut,
            "ease-in-out" => Easing::EaseInOut,
            _ => return None,
        })
    }
}
