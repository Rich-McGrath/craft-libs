//! Strict placement accepts a decimal literal. Partial placement can also
//! project a small affine function of time. No scripting engine or calls.
use super::{Reason as R, formula};
use craft_aep::{CompHeader, Layer, PropNode, Property};

pub(super) fn decimal(raw: &[u8]) -> Option<f64> {
    if raw.len() > 32 {
        return None;
    }
    let s = std::str::from_utf8(raw).ok()?.trim_ascii();
    let magnitude = s.strip_prefix('-').unwrap_or(s);
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let whole = match magnitude.split_once('.') {
        Some((whole, fraction)) if digits(fraction) => whole,
        Some(_) => return None,
        None => magnitude,
    };
    if !digits(whole) || (whole.len() > 1 && whole.starts_with('0')) {
        return None;
    }
    s.parse::<f64>().ok().filter(|n| n.abs() <= 100_000.)
}

// At most eight additive terms, with one global time occurrence. A product
// has at most two operands and a divisor must be constant and nonzero.
pub(super) fn affine(raw: &[u8]) -> Option<(f64, f64)> {
    if raw.len() > 128 {
        return None;
    }
    let mut rest = std::str::from_utf8(raw).ok()?.trim_ascii();
    let (mut value, mut slope) = (0., 0.);
    let mut timed = false;
    for i in 0..8 {
        let sign = match rest.as_bytes().first()? {
            b'-' => -1.,
            b'+' => 1.,
            _ if i == 0 => 1.,
            _ => return None,
        };
        if rest.starts_with(['+', '-']) {
            rest = &rest[1..];
        }
        let end = rest.find(['+', '-']).unwrap_or(rest.len());
        let term = rest[..end].trim_ascii();
        rest = &rest[end..];
        let (a, b, divide) = match term.find(['*', '/']) {
            Some(j) => (term[..j].trim_ascii(), term[j + 1..].trim_ascii(), term.as_bytes()[j] == b'/'),
            None => (term, "1", false),
        };
        let factor = |s: &str| if s == "time" { Some(1.) } else { decimal(s.as_bytes()) };
        let (left, right) = (factor(a)?, factor(b)?);
        if divide && (b == "time" || right == 0.) {
            return None;
        }
        let n = if divide { left / right } else { left * right };
        if a == "time" || b == "time" {
            if timed || a == b {
                return None;
            }
            timed = true;
            slope = sign * n;
        } else {
            value += sign * n;
        }
        if ![value, slope, n].iter().all(|x| x.abs() <= 100_000.) {
            return None;
        }
        if rest.is_empty() {
            return Some((value, slope));
        }
    }
    None
}

// Only source-independent categories cross the diagnostic boundary.
const CHANNELS: [&str; 24] = [
    "scale",
    "rotation",
    "opacity",
    "anchor",
    "position",
    "timing",
    "effect",
    "orientation",
    "unknown",
    "expr_controller",
    "expr_layer",
    "expr_key",
    "expr_ease",
    "expr_loop",
    "expr_sample",
    "expr_noise",
    "expr_conditional",
    "expr_math",
    "expr_text",
    "expr_clock",
    "expr_space",
    "expr_path",
    "expr_blocks",
    "expr_other",
];
#[path = "marker_expr.rs"]
mod marker_expr;
const EFFECT: u32 = 1 << 6;
const REMAP_HINTS: [&str; 32] = [
    "remap_if",
    "remap_ternary",
    "remap_linear",
    "remap_ease",
    "remap_ease_in",
    "remap_ease_out",
    "remap_clamp",
    "remap_this_layer",
    "remap_in",
    "remap_out",
    "remap_start",
    "remap_comp",
    "remap_duration",
    "remap_frame",
    "remap_marker",
    "remap_source",
    "remap_assign",
    "remap_braces",
    "remap_boolean",
    "remap_nearest",
    "remap_count",
    "remap_property",
    "remap_value",
    "remap_index",
    "remap_local",
    "remap_function",
    "remap_comment",
    "remap_quote",
    "remap_array",
    "remap_return",
    "remap_arithmetic",
    "remap_comparison",
];

fn timing_hints(src: &str) -> u32 {
    let mut rest = src.as_bytes();
    let mut flags = 0;
    while let Some((&c, next)) = rest.split_first() {
        if matches!(c, b'\'' | b'"' | b'`') || rest.starts_with(b"//") || rest.starts_with(b"/*") {
            flags |= 1 << if c == b'/' { 26 } else { 27 };
            let Some(n) = src.get(src.len() - rest.len()..).and_then(opaque_prefix) else { break };
            rest = &rest[n..];
            continue;
        }
        let n = rest.iter().take_while(|c| c.is_ascii_alphanumeric() || **c == b'_').count().max(1);
        let (token, tail) = rest.split_at(n);
        rest = tail;
        if matches!(c, b'=' | b'>' | b'<' | b'!') && next.starts_with(b"=") {
            flags |= 1 << 31;
            rest = next.strip_prefix(b"==").unwrap_or(&next[1..]);
            continue;
        }
        let index = match token {
            b"if" | b"else" => 0,
            b"?" => 1,
            b"linear" => 2,
            b"ease" => 3,
            b"easeIn" => 4,
            b"easeOut" => 5,
            b"clamp" => 6,
            b"thisLayer" => 7,
            b"inPoint" => 8,
            b"outPoint" => 9,
            b"startTime" => 10,
            b"thisComp" => 11,
            b"duration" => 12,
            b"frameDuration" | b"timeToFrames" | b"framesToTime" => 13,
            b"marker" => 14,
            b"source" => 15,
            b"=" => 16,
            b"{" | b"}" => 17,
            b"!" | b"&" | b"|" | b"true" | b"false" => 18,
            b"nearestKey" => 19,
            b"numKeys" => 20,
            b"thisProperty" | b"timeRemap" => 21,
            b"value" => 22,
            b"index" => 23,
            b"var" | b"let" | b"const" => 24,
            b"function" => 25,
            b"[" | b"]" => 28,
            b"return" => 29,
            b"+" | b"-" | b"*" | b"/" | b"%" => 30,
            b">" | b"<" => 31,
            _ => continue,
        };
        flags |= 1 << index;
    }
    flags
}
macro_rules! hints {
    ($channel:literal) => {
        [
            concat!($channel, "_controller"),
            concat!($channel, "_layer"),
            concat!($channel, "_key"),
            concat!($channel, "_ease"),
            concat!($channel, "_loop"),
            concat!($channel, "_sample"),
            concat!($channel, "_noise"),
            concat!($channel, "_conditional"),
            concat!($channel, "_math"),
            concat!($channel, "_text"),
            concat!($channel, "_clock"),
            concat!($channel, "_space"),
            concat!($channel, "_path"),
            concat!($channel, "_blocks"),
            concat!($channel, "_other"),
        ]
    };
}
const HINTS: [[&str; 15]; 4] = [hints!("scale"), hints!("opacity"), hints!("position"), hints!("timing")];

// Lexical hints only. Never retain tokens or report source strings, even on
// malformed input. Ignore quoted names and comments.
pub(super) fn expression_categories(src: &str) -> Vec<&'static str> {
    let bits = families(src);
    CHANNELS.into_iter().enumerate().filter_map(|(i, v)| (bits & (1 << i) != 0).then_some(v)).collect()
}

fn families(src: &str) -> u32 {
    let mut s = src.as_bytes();
    let mut result = 0;
    while let Some((&c, rest)) = s.split_first() {
        if c == b'/' && rest.starts_with(b"/") {
            s = rest.splitn(2, |v| matches!(v, b'\n' | b'\r')).nth(1).unwrap_or_default();
        } else if c == b'/' && rest.starts_with(b"*") {
            s = rest.windows(2).position(|p| p == b"*/").map_or(&[][..], |n| &rest[n + 2..]);
        } else if matches!(c, b'\'' | b'"' | b'`') {
            s = rest;
            while let Some((&v, next)) = s.split_first() {
                s = next;
                if v == c {
                    break;
                }
                if v == b'\\' {
                    s = s.get(1..).unwrap_or_default();
                }
            }
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let n = s.iter().take_while(|v| v.is_ascii_alphanumeric() || **v == b'_').count();
            let (word, tail) = s.split_at(n);
            s = tail;
            let index = match word {
                b"effect" | b"effects" => 9,
                b"comp" | b"layer" | b"parent" => 10,
                b"key" | b"nearestKey" | b"numKeys" => 11,
                b"linear" | b"ease" | b"easeIn" | b"easeOut" | b"clamp" => 12,
                b"loopIn" | b"loopOut" | b"loopInDuration" | b"loopOutDuration" => 13,
                b"valueAtTime" | b"velocityAtTime" | b"speedAtTime" => 14,
                b"wiggle" | b"seedRandom" | b"random" | b"noise" => 15,
                b"if" | b"else" | b"switch" => 16,
                b"Math" | b"sin" | b"cos" => 17,
                b"text" | b"sourceText" | b"sourceRectAtTime" => 18,
                b"time" | b"duration" | b"inPoint" | b"outPoint" | b"framesToTime" | b"timeToFrames" | b"frameDuration" | b"startTime" => 19,
                b"toComp" | b"toWorld" | b"fromComp" | b"fromWorld" => 20,
                b"path" | b"pointOnPath" | b"mask" => 21,
                b"var" | b"let" | b"function" | b"const" => 22,
                _ => continue,
            };
            result |= 1 << index;
        } else {
            if c == b'?' {
                result |= 1 << 16;
            }
            s = rest;
        }
    }
    if result == 0 { 1 << 23 } else { result }
}

impl Inspection {
    pub(super) fn projected_channels(&self) -> Vec<&'static str> {
        [
            "projected_timing",
            "projected_opacity",
            "projected_rotation",
            "projected_position",
            "projected_scale",
            "timing_unresolved",
            "timing_range",
            "timing_keys",
        ]
        .into_iter()
        .enumerate()
        .filter_map(|(i, name)| (self.projected & (1 << i) != 0).then_some(name))
        .chain(self.sampling_issue)
        .collect()
    }

    pub fn omit_remap(&mut self) {
        self.skipped_parent_expression = true;
        self.omissions |= 1 << 5;
    }
    /// Omitted animation categories. No source labels or expression data.
    pub(super) fn omitted_channels(&self) -> Vec<&'static str> {
        let mut bits = self.omissions;
        if self.skipped_effects {
            bits |= EFFECT;
        }
        if self.skipped_animation && bits == 0 {
            bits |= 1 << 8;
        }
        let mut codes = CHANNELS.into_iter().enumerate().filter_map(|(i, v)| (bits & (1 << i) != 0).then_some(v)).collect::<Vec<_>>();
        for (mask, names) in self.by_channel.iter().zip(HINTS) {
            codes.extend(names.into_iter().enumerate().filter_map(|(i, name)| (mask & (1 << (9 + i)) != 0).then_some(name)));
        }
        codes.extend(REMAP_HINTS.into_iter().enumerate().filter_map(|(i, name)| (self.time_hints & (1 << i) != 0).then_some(name)));
        codes.extend(self.fx_channels.iter().copied());
        codes.extend(marker_expr::codes(self.marker_hints));
        codes
    }
}

/// An expression may replace the remap clock or offset its authored values.
/// No source text is retained or evaluated as a script.
#[derive(Debug)]
pub(super) enum Remap {
    Absolute { seconds: f64, rate: f64 },
    Ramp(Vec<(i32, f64)>),
    Loop { before: bool, pingpong: bool },
    Value { offset: f64, factor: f64, stored: Option<f64> },
}

/// Bind references to the current time remap only. A dynamic selector,
/// an ambiguous member path, or an invalid key leaves the caller in
/// partial projection. Values are seconds, never property names or code.
pub(super) fn key_symbols(expr: &str, prop: Property<'_, '_>, layer: Layer<'_, '_>, h: &CompHeader) -> Option<String> {
    if expr.len() > 4096 {
        return None;
    }
    if !expr.contains("key") && !expr.contains("numKeys") {
        return Some(expr.to_owned());
    }
    let Some(PropNode::Property(remap)) = layer.properties()?.get("ADBE Time Remapping") else { return Some(expr.to_owned()) };
    if !std::ptr::eq(prop.chunk().as_chunk()?, remap.chunk().as_chunk()?) {
        return Some(expr.to_owned());
    }
    let bound;
    let expr = if expr.contains("marker") {
        let mut flags = 0;
        bound = marker_expr::bind(expr, layer, &mut flags)?;
        bound.as_str()
    } else {
        expr
    };
    if !expr.contains("key") && !expr.contains("numKeys") {
        return Some(expr.to_owned());
    }
    let info = layer.header()?;
    if !formula::zero_clock(h)
        || prop.dims() != Some(1)
        || info.start.den <= 0
        || info.stretch_den == 0
        || u32::try_from(info.stretch).ok() != Some(info.stretch_den)
    {
        return None;
    }
    let offset = info.start.num as f64 / info.start.den as f64;
    let freq = f64::from(prop.time_scale().filter(|v| *v > 0)?);
    let records = prop.keys()?;
    if records.len() > 512 || records.is_empty() {
        return None;
    }
    let mut keys = Vec::new();
    for k in records.keyframes() {
        let t = offset + f64::from(k.time_units()?) / freq;
        let v = k.scalar_value()?;
        if t.abs() > 100_000. || !v.is_finite() || v.abs() > 100_000. || keys.last().is_some_and(|&(at, _)| at >= t) {
            return None;
        }
        keys.push((t, v));
    }
    substitute_keys(expr, &keys)
}

fn key_index(arg: &str, n: usize) -> Option<usize> {
    let integer = |s: &str| {
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'))).then(|| s.parse::<usize>().ok()).flatten()
    };
    let index = if let Some(rest) =
        ["numKeys", "thisProperty.numKeys", "timeRemap.numKeys", "thisLayer.timeRemap.numKeys"].into_iter().find_map(|k| arg.strip_prefix(k))
    {
        let rest = rest.trim_ascii();
        if rest.is_empty() { n } else { n.checked_sub(integer(rest.strip_prefix('-')?.trim_ascii())?)? }
    } else {
        integer(arg)?
    };
    index.checked_sub(1).filter(|i| *i < n)
}

fn opaque_prefix(s: &str) -> Option<usize> {
    if s.starts_with("//") {
        return Some(s.find(['\r', '\n']).unwrap_or(s.len()));
    }
    if let Some(body) = s.strip_prefix("/*") {
        return Some(body.find("*/")? + 4);
    }
    let quote = s.as_bytes()[0];
    if !matches!(quote, b'\'' | b'"' | b'`') {
        return Some(0);
    }
    let mut escaped = false;
    for (i, c) in s.bytes().enumerate().skip(1) {
        if !escaped && c == quote {
            return Some(i + 1);
        }
        escaped = !escaped && c == b'\\';
    }
    None
}

fn substitute_keys(mut s: &str, keys: &[(f64, f64)]) -> Option<String> {
    if !s.is_ascii() || s.len() > 4096 || keys.is_empty() {
        return None;
    }
    let mut out = String::new();
    let word = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'$');
    while !s.is_empty() {
        let n = s.bytes().take_while(|v| word(*v)).count();
        if n == 0 {
            let n = opaque_prefix(s)?.max(1);
            out.push_str(&s[..n]);
            s = &s[n..];
            continue;
        }
        let (token, rest) = s.split_at(n);
        s = rest;
        if out.trim_ascii_end().ends_with('.') {
            out.push_str(token);
            continue;
        }
        match token {
            "numKeys" | "thisProperty.numKeys" | "timeRemap.numKeys" | "thisLayer.timeRemap.numKeys" => out.push_str(&keys.len().to_string()),
            "key" | "thisProperty.key" | "timeRemap.key" | "thisLayer.timeRemap.key" => {
                let (arg, tail) = s.trim_ascii_start().strip_prefix('(')?.split_once(')')?;
                let index = key_index(arg.trim_ascii(), keys.len())?;
                let &(at, value) = keys.get(index)?;
                let (v, next) = if let Some(member) = tail.trim_ascii_start().strip_prefix('.') {
                    let member = member.trim_ascii_start();
                    if let Some(next) = member.strip_prefix("time") {
                        (at, next)
                    } else if let Some(next) = member.strip_prefix("index") {
                        ((index + 1) as f64, next)
                    } else {
                        (value, member.strip_prefix("value")?)
                    }
                } else {
                    (value, tail)
                };
                if next.bytes().next().is_some_and(word) {
                    return None;
                }
                let value = format!("{v:.15}");
                out.push_str(value.trim_end_matches('0').trim_end_matches('.'));
                s = next;
            }
            _ => out.push_str(token),
        }
        if out.len() > 4096 {
            return None;
        }
    }
    Some(out)
}

impl Remap {
    pub fn parse(expr: &str, clock: u32, stored: Option<f64>) -> Option<Self> {
        if clock == 0 || expr.len() > 512 || expr.is_empty() {
            return None;
        }
        if let Some((name, args)) = expr.split_once('(')
            && matches!(name.trim_ascii(), "loopIn" | "loopOut")
        {
            let args = args.strip_suffix(')')?.trim_ascii();
            let mode = match args.split_once(',') {
                None => args,
                Some((s, n)) if !s.trim_ascii().is_empty() && n.trim_ascii() == "0" => s.trim_ascii(),
                _ => return None,
            };
            let pingpong = match mode {
                "" | "'cycle'" | "\"cycle\"" => false,
                "'pingpong'" | "\"pingpong\"" => true,
                _ => return None,
            };
            return Some(Self::Loop { before: name.trim_ascii() == "loopIn", pingpong });
        }
        if let Some((seconds, rate)) = affine(expr.as_bytes()) {
            return Some(Self::Absolute { seconds, rate });
        }
        if expr.starts_with("linear(") && !expr.contains("value") && !expr.contains('?') {
            return Some(Self::Ramp(formula::scalar(expr, 0., clock)?));
        }
        let rest = expr.strip_prefix("value")?.trim_ascii_start();
        let (op, k) = rest.split_at_checked(1)?;
        let k = decimal(k.trim_ascii().as_bytes())?;
        let (offset, factor) = match op {
            "+" => (k, 1.),
            "-" if !rest.starts_with("--") => (-k, 1.),
            "*" => (0., k),
            "/" if k != 0. => (0., 1. / k),
            _ => return None,
        };
        (factor.abs() <= 100_000.).then_some(Self::Value { offset, factor, stored })
    }
}

pub type GradientStops = Vec<(f64, [f32; 4])>;
// Radial, start, end, stops, opacity and provenance of the color record.
pub type VectorGradient = (bool, [f64; 2], [f64; 2], GradientStops, f64, &'static str, Vec<(f64, f32)>);

pub type RadialShadow = ([f32; 4], [f64; 2], f64, f64, bool, f64, f64);
pub type RadialRamp = ([f32; 4], [f32; 4], [f64; 2], f64);

type Midtone = ((u32, u32, usize, usize), [f32; 4], [f32; 2]);

pub type NestedGroup = (u32, u32, f64, Vec<(i32, f64)>);
type LeafOpacity = (f64, Vec<(i32, f64)>);

#[derive(Default, Debug)]
pub(super) struct Inspection {
    pub groups: Vec<NestedGroup>,
    pub spaces: Vec<super::NestedSpace>,
    pub local_motion: Vec<(i32, [f64; 7])>,
    pub local_opacity: Option<LeafOpacity>,
    pub switches: Vec<(String, bool)>,
    pub width: Option<f64>,
    pub width_keys: Vec<(i32, f64)>,
    pub grid_shear: Vec<(i32, f64)>,
    pub grid: Option<craft_aep::Grid>,
    pub vector_gradient: Option<VectorGradient>,
    pub characters: Vec<[Vec<(i32, f64)>; 9]>,
    pub style_ramp: Option<(GradientStops, [f64; 7])>,
    pub vector_overlay: Option<([f32; 4], &'static str)>,
    pub vector_shadow: Option<super::Shadow>,
    pub vector_blend: Option<&'static str>,
    pub width_response: Option<[f64; 17]>,
    pub midtone: Option<Midtone>,
    pub gradient_weights: Vec<f32>,
    pub overlay_source: Option<(u32, u32, usize, usize)>,
    pub ramp_sources: [Option<(u32, u32, usize, usize)>; 2],
    pub glow_sources: [Option<(u32, u32, usize, usize)>; 2],
    pub glow_end: Option<[f32; 4]>,
    pub glow: Option<([f32; 4], f64, f64, f64)>,
    pub ramp: Option<([f32; 4], [f32; 4], f64, f64)>,
    pub radial: Option<RadialRamp>,
    pub shadow_source: Option<(u32, u32, usize, usize)>,
    pub radial_shadow: Option<RadialShadow>,
    pub radial_divisor: Option<f64>,
    pub rebased_inner: usize,
    pub stroke_source: Option<(u32, u32, usize, usize)>,
    pub fill_source: Option<(u32, u32, usize, usize)>,
    pub fx_channels: std::collections::BTreeSet<&'static str>,
    pub skipped_matte: bool,
    pub skipped_animation: bool,
    pub skipped_parent_expression: bool,
    omissions: u32,
    by_channel: [u32; 4],
    time_hints: u32,
    marker_hints: u16,
    pub projected: u8,
    pub sampling_issue: Option<&'static str>,
    pub remap: Option<Remap>,
    pub visible_time_range: Option<(i32, i32)>,
    pub animated: usize,
    pub position: formula::Motion,
    pub scale: formula::Motion,
    pub opacity_keys: Vec<(i32, f64)>,
    pub rotation_keys: Vec<(i32, f64)>,
    pub skipped_effects: bool,
    pub opacity: Option<f64>,
    pub rotation: Option<f64>,
    pub opacity_rate: f64,
    pub rotation_rate: f64,
}

impl Inspection {
    pub fn inherit(&mut self, parent: &Self, extra: bool, oriented: bool, effects: bool) {
        for switch in &parent.switches {
            if !self.switches.contains(switch) {
                self.switches.push(switch.clone());
            }
        }
        self.skipped_parent_expression |= parent.skipped_parent_expression;
        self.skipped_animation |= parent.skipped_animation || parent.skipped_effects || extra || oriented || effects;
        self.fx_channels.extend(&parent.fx_channels);
        self.omissions |= parent.omissions;
        self.time_hints |= parent.time_hints;
        self.marker_hints |= parent.marker_hints;
        self.projected |= parent.projected;
        self.sampling_issue = self.sampling_issue.or(parent.sampling_issue);
        for (bits, inherited) in self.by_channel.iter_mut().zip(parent.by_channel) {
            *bits |= inherited;
        }
        if parent.skipped_effects || effects {
            self.omissions |= EFFECT;
        }
        if oriented {
            self.omissions |= 1 << 7;
        }
        if extra || (parent.skipped_animation && parent.omissions == 0) {
            self.omissions |= 1 << 8;
        }
    }
}
pub(super) fn scan(layer: Layer<'_, '_>, leaf: bool, partial: bool, dependent: bool, comp: &CompHeader) -> Option<Inspection> {
    let mut reason = R::Expression;
    inspect(layer, leaf, partial, dependent, comp, false, &mut reason)
}

pub(super) fn parent(layer: Layer<'_, '_>, comp: &CompHeader, transform_only: bool) -> Result<Inspection, R> {
    let mut reason = R::ParentExpression;
    inspect(layer, false, true, false, comp, transform_only, &mut reason).ok_or(reason)
}

fn inspect(
    layer: Layer<'_, '_>,
    leaf: bool,
    partial: bool,
    dependent: bool,
    comp: &CompHeader,
    transform_only: bool,
    reason: &mut R,
) -> Option<Inspection> {
    let mut result = Inspection::default();
    // Partial projection keeps authored animation under explicitly flagged omissions.
    let effects = if partial {
        match layer.properties()?.get("ADBE Effect Parade") {
            Some(PropNode::Group(g)) => g.chunk().as_chunk(),
            _ => None,
        }
    } else {
        None
    };
    // Exclude only auxiliary animation. Keep transform, time, text source
    // and mask keys in the exact accounting used by the projection.
    let properties = layer.properties()?;
    let protected = ["ADBE Transform Group", "ADBE Mask Parade"].map(|name| match properties.get(name) {
        Some(PropNode::Group(g)) => g.chunk().as_chunk(),
        _ => None,
    });
    let remap = match properties.get("ADBE Time Remapping") {
        Some(PropNode::Property(p)) => p.chunk().as_chunk(),
        _ => None,
    };
    let source_text = layer.source_text_property().and_then(|p| p.chunk().as_chunk());
    let mut protected_depth = None;
    let mut at = None;
    let root = if transform_only {
        let PropNode::Group(group) = layer.properties()?.get("ADBE Transform Group")? else { return None };
        group.chunk()
    } else {
        layer.chunk()
    };
    let ignored = if transform_only {
        match layer.properties()?.find(&["ADBE Transform Group", "ADBE Opacity"]) {
            Some(PropNode::Property(p)) => p.chunk().as_chunk(),
            _ => None,
        }
    } else {
        None
    };
    for (depth, node) in root.descendants() {
        if protected_depth.is_some_and(|d| depth <= d) {
            protected_depth = None;
        }
        if let Some(c) = node.as_chunk()
            && protected.iter().flatten().any(|g| std::ptr::eq(*g, c))
        {
            protected_depth = Some(depth);
        }
        if at.is_some_and(|d| depth <= d) {
            at = None;
        }
        if let (Some(stack), Some(c)) = (effects, node.as_chunk())
            && std::ptr::eq(stack, c)
        {
            at = Some(depth);
        }
        if !node.is_list(b"tdbs") {
            continue;
        }
        *reason = R::ParentExpressionRecord;
        let p = Property::from_chunk(node)?;
        if let Some(opacity) = ignored
            && std::ptr::eq(node.as_chunk()?, opacity)
        {
            continue;
        }
        if at.is_some() {
            result.skipped_effects |= p.is_animated() || node.child(b"Utf8").is_some() || p.expression_flags().is_some_and(|f| f.byte_120 == 1);
            continue;
        }
        let auxiliary = partial
            && !transform_only
            && protected_depth.is_none()
            && ![remap, source_text].iter().flatten().any(|prop| node.as_chunk().is_some_and(|c| std::ptr::eq(*prop, c)));
        if auxiliary {
            // As with omitted effects, auxiliary property data can neither
            // drive a transform nor be evaluated during partial projection.
            result.skipped_animation |= p.is_animated() || node.child(b"Utf8").is_some() || p.expression_flags().is_some_and(|f| f.byte_120 == 1);
            continue;
        }
        result.animated += usize::from(p.is_animated());
        *reason = R::ParentExpressionSource;
        let mut sources = node.children().filter(|n| n.is(b"Utf8"));
        let Some(source) = sources.next() else {
            if p.expression_flags().is_some_and(|f| f.byte_120 == 1) {
                return None;
            }
            continue;
        };
        // The route resolver validated this exact property as a static
        // reference. Never exempt another expression on the same layer.
        if dependent && partial && leaf && std::ptr::eq(node.as_chunk()?, layer.source_text_property()?.chunk().as_chunk()?) {
            continue;
        }
        if sources.next().is_some() || node.children().filter(|n| n.is(b"tdb4")).count() != 1 {
            return None;
        }
        *reason = R::ParentExpressionFlags;
        let flags = p.expression_flags()?;
        if flags.byte_120 != 1 || flags.byte_119 > 1 {
            return None;
        }
        let raw = source.bytes()?;
        if partial && flags.disabled() {
            continue;
        }
        let is_target = |name| {
            let PropNode::Property(prop) = layer.properties()?.find(&["ADBE Transform Group", name])? else { return None };
            // Same node in the parsed file. Identical property values alone
            // cannot distinguish an effect from a transform channel.
            std::ptr::eq(node.as_chunk()?, prop.chunk().as_chunk()?).then_some(())
        };

        // Only well-formed transform properties may fall back to their own
        // authored curves. Corrupt records and unsupported leaves still fail.
        let mut parse = || {
            let expr = formula::body(raw)?;
            let normalized;
            let expr =
                if partial && ["inPoint", "outPoint", "startTime", "thisComp.duration", "thisComp.frameDuration"].iter().any(|k| expr.contains(k)) {
                    normalized = formula::clock_symbols(expr, &layer.header()?, comp)?;
                    normalized.as_str()
                } else {
                    expr
                };
            if partial && expr == "value" {
                return Some(());
            }
            if partial && !leaf && !transform_only && remap.is_some_and(|c| node.as_chunk().is_some_and(|n| std::ptr::eq(c, n))) {
                if p.dims() != Some(1) || !formula::zero_clock(comp) {
                    return None;
                }
                let stored = if p.is_animated() { None } else { p.static_value().and_then(|v| v.first().copied()) };
                let resolved = key_symbols(expr, p, layer, comp)?;
                result.remap = Some(Remap::parse(&resolved, comp.time_base.timescale, stored)?);
                return Some(());
            }
            if partial && is_target("ADBE Scale").is_some() && matches!(p.dims()?, 2 | 3) {
                // A scale expression independent of value replaces even an
                // animated base. Never substitute the first key for value.
                if p.is_animated() && expr.contains("value") {
                    return None;
                }
                let base = layer.transform(comp.width.into(), comp.height.into())?.scale_percent.value;
                let curve = formula::position(expr, [base[0], base[1]], comp)?;
                if curve.iter().any(|(_, v)| v.iter().any(|n| n.abs() > 1000.)) {
                    return None;
                }
                result.scale = curve;
                return Some(());
            }
            if p.is_animated() || node.children().filter(|n| n.is(b"cdat")).count() != 1 {
                return None;
            }
            if partial && is_target("ADBE Position").is_some() && matches!(p.dims()?, 2 | 3) {
                let pos = layer.transform(comp.width.into(), comp.height.into())?.position.value;
                result.position = formula::position(expr, [pos[0], pos[1]], comp)?;
                return Some(());
            }
            if (!leaf && !partial) || p.dims()? != 1 {
                return None;
            }
            let opacity = is_target("ADBE Opacity").is_some();
            if !opacity && is_target("ADBE Rotate Z").is_none() {
                return None;
            }
            let mut keys = Vec::new();
            let (value, rate) = if !partial {
                (decimal(raw)?, 0.)
            } else if let Some(line) = affine(expr.as_bytes()) {
                line
            } else {
                let tr = layer.transform(comp.width.into(), comp.height.into())?;
                let base = if opacity { tr.opacity_percent.value } else { tr.rotation_degrees.value };
                keys = formula::scalar(expr, base, comp.time_base.timescale)?;
                if keys.len() > 1 && !formula::zero_clock(comp) {
                    return None;
                }
                (keys.first()?.1, 0.)
            };
            if opacity && (!(0.0..=100.).contains(&value) || keys.iter().any(|k| !(0.0..=100.).contains(&k.1))) {
                return None;
            }
            if flags.disabled() {
                return Some(());
            }
            if keys.len() == 1 {
                keys.clear();
            }
            if opacity {
                result.opacity = Some(value);
                result.opacity_rate = rate;
                result.opacity_keys = keys;
            } else {
                result.rotation = Some(value);
                result.rotation_rate = rate;
                result.rotation_keys = keys;
            }
            Some(())
        };
        if parse().is_none() {
            *reason = R::ParentExpressionLimit;
            if !partial || raw.len() > 65_536 {
                return None;
            }
            *reason = R::ParentExpressionSyntax;
            if raw.is_empty() || raw.contains(&0) || std::str::from_utf8(raw).is_err() {
                return None;
            }
            *reason = R::ParentExpression;
            let hints = families(std::str::from_utf8(raw).ok()?);
            result.omissions |= hints;
            let channel = ["ADBE Scale", "ADBE Opacity", "ADBE Position"]
                .iter()
                .position(|name| is_target(name).is_some())
                .or_else(|| remap.is_some_and(|c| node.as_chunk().is_some_and(|n| std::ptr::eq(c, n))).then_some(3));
            if let Some(index) = channel {
                result.by_channel[index] |= hints;
                if index == 3 {
                    let src = std::str::from_utf8(raw).ok()?;
                    result.time_hints |= timing_hints(src);
                    if src.contains("marker") {
                        let _ = marker_expr::bind(src, layer, &mut result.marker_hints);
                    }
                }
            }
            // Unrelated animators and expression-driven geometry can still
            // retain their authored tracks in a partial projection. Never
            // accept an invalid literal as an opacity or rotation value.
            if leaf {
                let vector = ["ADBE Position", "ADBE Scale", "ADBE Anchor Point"].iter().any(|name| is_target(name).is_some());
                let scalar = ["ADBE Rotate Z", "ADBE Opacity"].iter().any(|name| is_target(name).is_some());
                let expr = std::str::from_utf8(raw).ok()?;
                let referenced = [
                    "thisComp.",
                    "thisLayer.",
                    "effect(",
                    "comp(",
                    "transform.",
                    "wiggle(",
                    "ease(",
                    "loopOut(",
                    "loopIn(",
                    "if (",
                    "if(",
                    "var ",
                    "value.",
                    "text.",
                    "Math.",
                ]
                .iter()
                .any(|token| expr.contains(token));
                if vector || (scalar && (p.is_animated() || referenced)) {
                    result.skipped_animation = true;
                    continue;
                }
                return None;
            }
            let remap = !transform_only
                && p.dims()? == 1
                && matches!(layer.properties()?.get("ADBE Time Remapping"), Some(PropNode::Property(prop)) if std::ptr::eq(node.as_chunk()?, prop.chunk().as_chunk()?));
            // Only the supplied channels are projected. Preserve authored values
            // for other unsupported transform channels in a partial projection.
            if !remap && !transform_only && protected_depth.is_none() {
                return None;
            }
            let bit = if remap {
                5
            } else {
                ["ADBE Scale", "ADBE Rotate Z", "ADBE Opacity", "ADBE Anchor Point", "ADBE Position"]
                    .iter()
                    .position(|name| is_target(name).is_some())
                    .unwrap_or(8)
            };
            result.omissions |= 1 << bit;
            result.skipped_parent_expression = true;
        }
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    #[test]
    fn local_key_access_is_one_based_and_never_rewrites_other_properties() {
        let bind = |s| super::substitute_keys(s, &[(0.25, 0.), (1., 0.5), (2., 1.5)]);
        assert_eq!(
            bind("linear(time,key(1).time,key(numKeys).time,key(1).value,key(numKeys-1).value)").as_deref(),
            Some("linear(time,0.25,2,0,0.5)")
        );
        assert_eq!(bind("thisProperty.key( thisProperty.numKeys - 1 ).value").as_deref(), Some("0.5"));
        assert_eq!(bind("other.key(1).time").as_deref(), Some("other.key(1).time"));
        assert_eq!(bind("numKeys").as_deref(), Some("3"));
        assert_eq!(bind("key(2) + thisLayer.timeRemap.key(timeRemap.numKeys)").as_deref(), Some("0.5 + 1.5"));
        assert_eq!(bind("thisProperty.key(1).index").as_deref(), Some("1"));
        assert_eq!(bind("key(1)foo"), None);
        assert_eq!(bind("effect('key(1).value')(1)+key(2).time").as_deref(), Some("effect('key(1).value')(1)+1"));
        for bad in ["key(01).time", "key(0).time", "key(4).time", "key(foo()).time", "key(numKeys-99).time", "key(1).valueOf()", "key(1).time.foo"] {
            assert!(bind(bad).is_none());
        }
    }
    #[test]
    fn projected_channels_accumulate_across_nested_layers() {
        let mut child = super::Inspection { projected: 10, ..Default::default() };
        child.inherit(&super::Inspection { projected: 129, ..Default::default() }, false, false, false);
        assert_eq!(child.projected_channels(), ["projected_timing", "projected_opacity", "projected_position", "timing_keys"]);
    }
    #[test]
    fn remap_hints_have_fixed_categories_independent_of_strings() {
        let hints = super::timing_hints("if(time>=inPoint){x=linear(time,0,1,2,3);} // marker nearestKey");
        assert_eq!(hints, (1 << 0) | (1 << 8) | (1 << 17) | (1 << 16) | (1 << 2) | (1 << 31) | (1 << 26));
        assert_eq!(super::timing_hints("'outPoint'"), 1 << 27);
        assert_eq!(super::timing_hints("time == value ? 1:0"), (1 << 31) | (1 << 22) | (1 << 1));
    }
    #[test]
    fn diagnostics_only_report_recognized_code_categories() {
        assert_eq!(super::families("thisComp.layer('Math').effect(1)(1) // loopOut()"), (1 << 9) | (1 << 10));
        assert_eq!(super::families("loopOut('pingpong') /* time */"), 1 << 13);
        assert_eq!(super::families("weirdName(1234)"), 1 << 23);
    }
    #[test]
    fn bounded_constant_and_time_arithmetic() {
        assert_eq!(super::affine(b"20 + 3 * time - 6/2"), Some((17., 3.)));
        assert_eq!(super::affine(b"80-time/5"), Some((80., -0.2)));
        for bad in ["time*time", "1/time", "1/0", "value", "time;", "time()", "2**3", "1++2", "1+", "0x20", "1e6", "20/*x*/", "time+time"] {
            assert!(super::affine(bad.as_bytes()).is_none());
        }
    }
    #[test]
    fn accept_only_a_complete_unambiguous_decimal() {
        assert_eq!(super::decimal(b"62.5"), Some(62.5));
        assert_eq!(super::decimal(b" -0.25\r\n"), Some(-0.25));
        for invalid in ["", "-", ".5", "1.", "01", "1.2.3", "1e2", "0x10", "NaN", "1+1", "value", "time", "20;0", "20\0", "20/* */", "100001"] {
            assert!(super::decimal(invalid.as_bytes()).is_none());
        }
        assert!(super::decimal(&[b'1'; 33]).is_none());
        assert!(super::decimal(&[0xff]).is_none());
    }
}
