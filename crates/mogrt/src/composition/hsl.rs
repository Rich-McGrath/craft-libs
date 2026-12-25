//! Bounded color algebra. No dynamic lookups or script evaluation.
use super::{Color, literal};

fn rgb([h, s, l, a]: Color) -> Color {
    let v = s * l.min(1. - l);
    let c = |n: f32| {
        let k = (n + h * 12.).rem_euclid(12.);
        l - v * (k - 3.).min(9. - k).clamp(-1., 1.)
    };
    [c(0.), c(8.), c(4.), a]
}
fn hsl([r, g, b, a]: Color) -> Color {
    let hi = r.max(g).max(b);
    let lo = r.min(g).min(b);
    let d = hi - lo;
    let l = (lo + hi) / 2.;
    if d == 0. {
        return [0., 0., l, a];
    }
    let h = if hi == r {
        (g - b) / d
    } else if hi == g {
        (b - r) / d + 2.
    } else {
        (r - g) / d + 4.
    };
    [h.rem_euclid(6.) / 6., d / (1. - (2. * l - 1.).abs()), l, a]
}
fn component(s: &str) -> Option<(&str, usize)> {
    let (id, n) = s.trim_ascii().strip_suffix(']')?.split_once('[')?;
    let n = match n.trim_ascii() {
        "0" => 0,
        "1" => 1,
        "2" => 2,
        "3" => 3,
        _ => return None,
    };
    Some((id.trim_ascii(), n))
}
#[derive(Default)]
struct Vars<'a> {
    colors: std::collections::BTreeMap<&'a str, Color>,
    scalars: std::collections::BTreeMap<&'a str, f32>,
}
fn unwrap_term(mut s: &str) -> &str {
    s = s.trim_ascii();
    for _ in 0..4 {
        let Some(inner) = s.strip_prefix('(').and_then(|x| x.strip_suffix(')')) else { break };
        if inner.contains(['(', ')']) {
            break;
        }
        s = inner.trim_ascii();
    }
    s
}
fn scalar(s: &str, vars: &Vars<'_>) -> Option<f32> {
    let mut v = 1.;
    for (i, term) in unwrap_term(s).split('*').enumerate() {
        if i >= 4 {
            return None;
        }
        let term = unwrap_term(term);
        v *= if let Some((id, n)) = component(term) {
            vars.colors.get(id)?[n]
        } else if let Some(n) = vars.scalars.get(term) {
            *n
        } else if term.starts_with('.') {
            literal::decimal(format!("0{term}").as_bytes())? as f32
        } else {
            literal::decimal(term.as_bytes())? as f32
        };
    }
    (0.0..=100.).contains(&v).then_some(v)
}
fn vector(s: &str, vars: &Vars<'_>, read: &impl Fn(&str) -> Option<Color>, depth: u8) -> Option<Color> {
    if depth > 5 {
        return None;
    }
    let s = s.trim_ascii();
    if let Some(inner) = s.strip_prefix('(').and_then(|x| x.strip_suffix(')')) {
        return vector(inner, vars, read, depth + 1);
    }
    for (name, f) in [("rgbToHsl", hsl as fn(Color) -> Color), ("hslToRgb", rgb)] {
        if let Some(rest) = s.strip_prefix(name) {
            let inner = rest.trim_ascii_start().strip_prefix('(')?.strip_suffix(')')?;
            let mut v = vector(inner, vars, read, depth + 1)?;
            if name == "hslToRgb" {
                v[1] = v[1].min(1.);
                v[2] = v[2].min(1.);
            }
            if v[1] > 1. || v[2] > 1. || v[3] > 1. {
                return None;
            }
            return Some(f(v));
        }
    }
    if let Some(body) = s.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
        let mut iter = body.split(',');
        let mut c = [1.; 4];
        for (i, x) in c.iter_mut().enumerate() {
            let Some(term) = iter.next() else { return (i == 3).then_some(c) };
            *x = scalar(term, vars)?;
        }
        return iter.next().is_none().then_some(c);
    }
    if let Some(c) = vars.colors.get(s) {
        return Some(*c);
    }
    read(s)
}
pub(super) fn resolve(s: &str, read: impl Fn(&str) -> Result<Color, &'static str>) -> Result<Color, &'static str> {
    let error = std::cell::Cell::new("color_hsl_formula");
    let lookup = |src: &str| match read(src) {
        Ok(c) => Some(c),
        Err(e) => {
            error.set(if src.contains("effect(") { e } else { "color_hsl_term" });
            None
        }
    };
    let body = statements(s).ok_or("color_hsl_delimiter")?;
    evaluate(&body, &lookup, &error).ok_or(error.get())
}
fn statements(s: &str) -> Option<String> {
    let mut out = String::new();
    let mut quote = None;
    let mut depth = 0usize;
    for ch in s.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None
            }
            if matches!(ch, ';' | '\r' | '\n' | '\\') {
                return None;
            }
        } else {
            match ch {
                '"' | '\'' => quote = Some(ch),
                '(' | '[' => depth = depth.checked_add(1)?,
                ')' | ']' => depth = depth.checked_sub(1)?,
                '\r' | '\n' if depth == 0 => {
                    if !out.trim_ascii_end().ends_with(['=', '*', ';', '.']) {
                        out.push(';')
                    }
                    continue;
                }
                _ => {}
            }
        }
        out.push(ch);
    }
    (quote.is_none() && depth == 0).then_some(out)
}
fn evaluate(s: &str, read: &impl Fn(&str) -> Option<Color>, error: &std::cell::Cell<&'static str>) -> Option<Color> {
    if s.len() > 4096 || !s.contains("hslToRgb") {
        return None;
    }
    let mut vars = Vars::default();
    let mut statements = s.trim_ascii().trim_end_matches(';').split(';').filter(|x| !x.trim_ascii().is_empty()).peekable();
    for _ in 0..12 {
        let stmt = statements.next()?.trim_ascii();
        if statements.peek().is_none() && !stmt.contains('=') {
            error.set("color_hsl_output");
            return vector(stmt, &vars, read, 0).filter(|c| c.iter().all(|x| (0.0..=1.).contains(x)));
        }
        error.set("color_hsl_assignment");
        let (lhs, rhs) = stmt.split_once('=')?;
        let lhs = lhs.trim_ascii();
        let target = lhs.trim_end_matches('*').trim_ascii();
        if let Some((id, n)) = component(target) {
            error.set("color_hsl_component");
            let v = scalar(rhs, &vars)?;
            let old = &mut vars.colors.get_mut(id)?[n];
            *old = if lhs == target {
                v
            } else if lhs.strip_suffix('*')?.trim_ascii() == target {
                *old * v
            } else {
                return None;
            };
            if !(0.0..=100.).contains(old) {
                return None;
            }
            continue;
        }
        let id = ["var ", "let ", "const "].into_iter().find_map(|prefix| lhs.strip_prefix(prefix)).unwrap_or(lhs).trim_ascii();
        if id.is_empty() || id.len() > 64 || id.as_bytes()[0].is_ascii_digit() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return None;
        }
        if let Some(v) = scalar(rhs, &vars) {
            vars.colors.remove(id);
            vars.scalars.insert(id, v);
            continue;
        }
        error.set("color_hsl_vector");
        let color = vector(rhs, &vars, read, 0)?;
        if statements.peek().is_none() && id == lhs {
            return Some(color).filter(|c| c.iter().all(|v| (0.0..=1.).contains(v)));
        }
        vars.scalars.remove(id);
        vars.colors.insert(id, color);
    }
    None
}
#[test]
fn hsl_scales_only_requested_channels() {
    let read = |s: &str| (s == "effect(1)(1)").then_some([1., 0., 0., 0.8]);
    let expected = Some([0.5, 0., 0., 0.8]);
    let read = |s: &str| read(s).ok_or("no_source");
    assert_eq!(resolve("x=rgbToHsl(effect(1)(1))\narr=[x[0],\nx[1],\n(x[2]*.5),x[3]]\nhslToRgb(arr)", read).ok(), expected);
    assert_eq!(resolve("x=rgbToHsl(effect(1)(1))\r\nf=.5\r\nx[2]=x[2]*f\nresult=hslToRgb(x)", read).ok(), expected);
    assert_eq!(resolve("var x=rgbToHsl(effect(1)(1));hslToRgb([x[0],x[1],x[2]*.5,x[3]])", read).ok(), expected);
    assert_eq!(resolve("x=rgbToHsl(effect(1)(1));x[2]*=0.5;hslToRgb(x);", read).ok(), expected);
    assert_eq!(resolve("x=rgbToHsl(effect(1)(1));x[4]*=0.5;hslToRgb(x);", read).ok(), None);
    assert_eq!(resolve("x=rgbToHsl(effect(1)(1));x[2]=call();hslToRgb(x);", read).ok(), None);
}
