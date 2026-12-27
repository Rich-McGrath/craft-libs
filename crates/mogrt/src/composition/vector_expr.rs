//! Typed vector references and component arithmetic. Only resolve explicit 2D
//! tracks and measurable extents. Point text uses the optional shaping callback.
use super::{Pick, Track, argument, curves, field, formula, numeric, owner, reference};
use craft_aep::{CompHeader, Layer, LayerType, Project, PropNode, ValueSource};
#[derive(Clone, Debug, PartialEq)]
enum Value {
    Scalar(Track),
    Pair([Track; 2]),
    Box([f64; 4]),
}
fn scalar(x: f64) -> Value {
    Value::Scalar(vec![(0, x)])
}
fn pair([x, y]: [f64; 2]) -> Value {
    Value::Pair([vec![(0, x)], vec![(0, y)]])
}

fn combine(a: &Track, b: &Track, op: u8) -> Option<Track> {
    let mut times = a.iter().chain(b).map(|k| k.0).collect::<Vec<_>>();
    times.sort_unstable();
    times.dedup();
    if times.len() > 512 || (matches!(op, b'*' | b'/') && b.len() > 1 && (a.len() > 1 || op == b'/')) {
        return None;
    }
    times
        .into_iter()
        .map(|t| {
            let (x, y) = (numeric::at(a, t)?, numeric::at(b, t)?);
            let z = match op {
                b'+' => x + y,
                b'-' => x - y,
                b'*' => x * y,
                b'/' if y != 0. => x / y,
                _ => return None,
            };
            (z.abs() <= 1e6).then_some((t, z))
        })
        .collect()
}
fn operation(a: Value, b: Value, op: u8) -> Option<Value> {
    use Value::{Pair, Scalar};
    Some(match (a, b, op) {
        (Pair([x, y]), Pair([u, v]), b'+' | b'-') => Pair([combine(&x, &u, op)?, combine(&y, &v, op)?]),
        (Pair([x, y]), Scalar(s), b'*' | b'/') | (Scalar(s), Pair([x, y]), b'*') => Pair([combine(&x, &s, op)?, combine(&y, &s, op)?]),
        (Scalar(x), Scalar(y), _) => Scalar(combine(&x, &y, op)?),
        _ => return None,
    })
}
fn component(value: Value, tail: &str) -> Option<Value> {
    match (value, tail.trim_ascii()) {
        (a, "") => Some(a),
        (Value::Pair([x, _]), "[0]" | ".x") => Some(Value::Scalar(x)),
        (Value::Pair([_, y]), "[1]" | ".y") => Some(Value::Scalar(y)),
        (Value::Box(b), s) => Some(scalar(b[[".left", ".top", ".width", ".height"].iter().position(|k| *k == s)?])),
        _ => None,
    }
}
fn text_rect(args: &[&str], paragraph: Option<[f64; 4]>, measure: impl FnOnce() -> Option<[f64; 4]>) -> Option<[f64; 4]> {
    let bounds = match args {
        ["time" | "0", "true"] => paragraph.or_else(measure)?,
        ["" | "time" | "0"] | ["time" | "0", "false"] => measure()?,
        [t] | [t, "false"] if super::decimal(t.as_bytes()).is_some_and(|x| x.abs() <= 86400.) => measure()?,
        [t, "true"] if super::decimal(t.as_bytes()).is_some_and(|x| x.abs() <= 86400.) => paragraph.or_else(measure)?,
        _ => return None,
    };
    (bounds.iter().all(|v| v.abs() <= 100_000.) && bounds[2] >= 0. && bounds[3] >= 0.).then_some(bounds)
}

fn source<'f, 'a>(p: &Project<'f, 'a>, layer: Layer<'f, 'a>, h: &CompHeader, s: &str, position: bool, allow_scale: bool) -> Option<Value> {
    if let Some((r, tail)) = reference(s) {
        if tail.is_empty()
            && let Some(track) = super::read(p, layer, h, r)
        {
            return Some(Value::Scalar(track));
        }
        // Static linked sliders may themselves read a controller. Preserve
        // the fast keyed path above and never freeze a varying dependency.
        if tail.is_empty()
            && let Some(n) = super::linked_scalar(p, layer, h, s).filter(|n| n.abs() <= 100_000.)
        {
            return Some(scalar(n));
        }
        let (r, _) = reference(s)?;
        let (l, f) = field(p, layer, h, r)?;
        if f.kind != craft_aep::ParamKind::Point || !position {
            return None;
        }
        let (w, height) = p.layer_source_size(&l)?;
        if w == 0 || height == 0 {
            return None;
        }
        let data = if f.is_animated() { keyed(l, h, f.stored()?, [w.into(), height.into()])? } else { pair(f.point_px(w.into(), height.into())?) };
        return component(data, tail);
    }
    let (comp, which, tail) = selector(s)?;
    let (l, [w, height]) = owner(p, layer, h, comp, which)?;
    field_value(p, l, h, [w, height], tail, allow_scale)
}

fn selector(s: &str) -> Option<(Option<&str>, Option<Pick<'_>>, &str)> {
    Some(if s.starts_with("comp(") {
        let (Pick::Name(name), rest) = argument(&s[4..])? else {
            return None;
        };
        let (pick, rest) = argument(rest.strip_prefix(".layer")?)?;
        (Some(name), Some(pick), rest.strip_prefix('.')?)
    } else if let Some(rest) = s.strip_prefix("thisComp.layer") {
        let (pick, rest) = argument(rest)?;
        (None, Some(pick), rest.strip_prefix('.')?)
    } else {
        (None, None, s.strip_prefix("thisLayer.").unwrap_or(s))
    })
}
fn field_value<'f, 'a>(p: &Project<'f, 'a>, l: Layer<'f, 'a>, h: &CompHeader, [w, height]: [u32; 2], tail: &str, allow_scale: bool) -> Option<Value> {
    let info = l.header()?;
    if info.is_three_d() || !matches!(info.layer_type, LayerType::Av | LayerType::Shape | LayerType::Text) {
        return None;
    }
    if tail == "text.sourceText.style.fontSize"
        && info.layer_type == LayerType::Text
        && l.text_document_count() == 1
        && l.source_text_property()?.expression_enabled() != Some(true)
    {
        let size = l.text_document()?.font_size;
        return (size > 0. && size <= 16384.).then(|| scalar(size));
    }
    if let Some(args) = tail.strip_prefix("sourceRectAtTime").and_then(|t| t.trim_ascii_start().strip_prefix('(')) {
        let (args, rest) = args.split_once(')')?;
        let args = args.split(',').map(str::trim_ascii).collect::<Vec<_>>();
        if !allow_scale && !matches!(args.first().copied(), Some("" | "0" | "time")) {
            return None;
        }
        let rect = match info.layer_type {
            LayerType::Text if l.text_document_count() == 1 => {
                let paragraph = l.text_document()?.text_box.map(|b| [b.x, b.y, b.width, b.height]);
                text_rect(&args, paragraph, || super::super::measure_text(l))?
            }
            LayerType::Av if matches!(args.as_slice(), ["" | "time" | "0"] | ["time" | "0", "false"]) => {
                let (x, y) = p.layer_source_size(&l)?;
                [0., 0., x.into(), y.into()]
            }
            _ => return None,
        };
        return component(Value::Box(rect), rest);
    }
    let tr = l.transform(w, height)?;
    let tail = tail.strip_prefix("transform.").unwrap_or(tail);
    let (name, tracked, mul, rest) = if let Some(rest) = tail.strip_prefix("position") {
        ("ADBE Position", tr.position, [1.; 2], rest)
    } else {
        ("ADBE Scale", tr.scale_percent, [100.; 2], tail.strip_prefix("scale")?)
    };
    let group = l.properties()?;
    let prop = match group.find(&["ADBE Transform Group", name]) {
        Some(PropNode::Property(prop)) if prop.expression_enabled() != Some(true) => Some(prop),
        Some(PropNode::Property(prop)) if allow_scale && name == "ADBE Scale" && !prop.is_animated() => {
            // Width-linked scale on a measured sibling. Resolve only one
            // reference level and require a constant pair, so a cycle or
            // a second clock cannot feed the rectangle.
            let body = super::alias::expand(&prop.expression()?)?;
            let base = [tracked.value[0], tracked.value[1]];
            let mut calls = 0;
            let mut eval = Eval {
                bindings: vec![("value".into(), pair(base))],
                budget: 64,
                lookup: |s: &str| {
                    calls += 1;
                    if calls > 8 {
                        return None;
                    }
                    match s {
                        "thisComp.width" => Some(scalar(w.into())),
                        "thisComp.height" => Some(scalar(height.into())),
                        _ => source(p, l, h, s, false, false),
                    }
                },
            };
            let v = eval.run(&statements(&body))?;
            let [(_, xy)] = v.as_slice() else { return None };
            if !xy.iter().all(|x| x.abs() <= 1000.) {
                return None;
            }
            return component(pair(*xy), rest.strip_prefix(".value").unwrap_or(rest));
        }
        None => None,
        _ => return None,
    };
    if name == "ADBE Position" && ["ADBE Position_0", "ADBE Position_1"].iter().any(|n| group.find(&["ADBE Transform Group", n]).is_some()) {
        return None;
    }
    let value = match tracked.source {
        ValueSource::Keyframed => keyed(l, h, prop?, mul)?,
        ValueSource::Default | ValueSource::Stored => pair([tracked.value[0], tracked.value[1]]),
        _ => return None,
    };
    component(value, rest.strip_prefix(".value").unwrap_or(rest))
}
fn keyed(l: Layer<'_, '_>, h: &CompHeader, prop: craft_aep::Property<'_, '_>, mul: [f64; 2]) -> Option<Value> {
    let info = l.header()?;
    if prop.time_scale() != Some(h.time_base.timescale) || info.stretch_den == 0 || u32::try_from(info.stretch).ok() != Some(info.stretch_den) {
        return None;
    }
    let start = crate::composition::graph::timing::ticks(info.start, h.time_base.timescale).ok()?;
    let mut x = vec![];
    let mut y = vec![];
    for (t, v) in curves::keys(prop, |v| Some([*v.first()? * mul[0], *v.get(1)? * mul[1]]))? {
        let at = t.checked_add(start)?;
        x.push((at, v[0]));
        y.push((at, v[1]));
    }
    Some(Value::Pair([x, y]))
}

struct Eval<F> {
    bindings: Vec<(String, Value)>,
    budget: u8,
    lookup: F,
}
fn arm(s: &str) -> Option<&str> {
    let s = s.trim_ascii().trim_end_matches(';').trim_ascii_end();
    let s = if let Some(rest) = s.strip_prefix('{') { rest.strip_suffix('}')? } else { s };
    let s = s.trim_ascii().trim_end_matches(';');
    Some(s)
}
impl<F: FnMut(&str) -> Option<Value>> Eval<F> {
    fn constant(&mut self, s: &str, d: u8) -> Option<f64> {
        let Value::Scalar(values) = self.expr(s, d)? else { return None };
        let x = values.first()?.1;
        values.iter().all(|k| k.1 == x).then_some(x)
    }
    fn select(&mut self, test: &str, left: &str, right: &str, d: u8) -> Option<Value> {
        let yes = self.condition(test, d)?;
        if left.trim_ascii().is_empty() || right.trim_ascii().is_empty() {
            return None;
        }
        self.expr(if yes { left } else { right }, d)
    }
    fn condition(&mut self, test: &str, d: u8) -> Option<bool> {
        for op in ["<=", ">=", "==", "!=", "<", ">"] {
            if let Some((a, b)) = test.trim_ascii().split_once(op) {
                let x = self.constant(a, d)?;
                let y = self.constant(b, d)?;
                let yes = match op {
                    "<=" => x <= y,
                    ">=" => x >= y,
                    "==" => x == y,
                    "!=" => x != y,
                    "<" => x < y,
                    _ => x > y,
                };
                return Some(yes);
            }
        }
        None
    }
    fn expr(&mut self, s: &str, depth: u8) -> Option<Value> {
        if depth > 12 {
            return None;
        }
        self.budget = self.budget.checked_sub(1)?;
        let s = s.trim_ascii();
        let mut quote = None;
        let mut level = 0usize;
        let mut op = None;
        let mut comma = None;
        let mut mul = None;
        let mut conditional = None;
        let mut colon = None;
        let mut arg = None;
        for (i, c) in s.bytes().enumerate() {
            if let Some(q) = quote {
                if c == q {
                    quote = None;
                }
                continue;
            }
            match c {
                b'"' | b'\'' => quote = Some(c),
                b'[' | b'(' => level += 1,
                b']' | b')' => level = level.checked_sub(1)?,
                b'?' if level == 0 => {
                    if conditional.replace(i).is_some() {
                        return None;
                    }
                }
                b':' if level == 0 => {
                    if colon.replace(i).is_some() {
                        return None;
                    }
                }
                b',' if level == 1 && s.starts_with('[') => comma = Some(i),
                b',' if level == 1 => arg = Some(i),
                b'+' | b'-' if level == 0 && i > 0 && !s[..i].trim_ascii_end().ends_with(['*', '/', '+', '-']) => op = Some((i, c)),
                b'*' | b'/' if level == 0 => mul = Some((i, c)),
                _ => {}
            }
        }
        if level != 0 || quote.is_some() {
            return None;
        }
        if let Some(q) = conditional {
            let k = colon?;
            if k <= q {
                return None;
            }
            return self.select(&s[..q], &s[q + 1..k], &s[k + 1..], depth + 1);
        }
        if let Some((i, c)) = op.or(mul) {
            return operation(self.expr(&s[..i], depth + 1)?, self.expr(&s[i + 1..], depth + 1)?, c);
        }
        if let Some(inner) = s.strip_prefix('-') {
            return operation(self.expr(inner, depth + 1)?, scalar(-1.), b'*');
        }
        for (prefix, apply) in [("Math.abs(", f64::abs as fn(f64) -> f64), ("Math.floor(", f64::floor), ("Math.ceil(", f64::ceil)] {
            if let Some(arg) = s.strip_prefix(prefix) {
                let n = self.constant(arg.strip_suffix(')')?, depth + 1)?;
                return n.is_finite().then(|| scalar(apply(n)));
            }
        }
        if let Some(inner) = s.strip_prefix('(') {
            return self.expr(inner.strip_suffix(')')?, depth + 1);
        }
        if s.starts_with('[') {
            let i = comma?;
            let (x, y) = (&s[1..i], s[i + 1..].strip_suffix(']')?);
            let Value::Scalar(x) = self.expr(x, depth + 1)? else {
                return None;
            };
            let Value::Scalar(y) = self.expr(y, depth + 1)? else {
                return None;
            };
            return Some(Value::Pair([x, y]));
        }
        if let Some(arg) = s.strip_prefix("Math.round(") {
            let n = self.constant(arg.strip_suffix(')')?, depth + 1)?;
            let floor = n.floor();
            return n.is_finite().then(|| scalar(if n - floor < 0.5 { floor } else { floor + 1. }));
        }
        if let Some(i) = arg
            && (s.starts_with("Math.min(") || s.starts_with("Math.max("))
            && s.ends_with(')')
        {
            let a = self.constant(&s[9..i], depth + 1)?;
            let b = self.constant(&s[i + 1..s.len() - 1], depth + 1)?;
            return Some(scalar(if s.starts_with("Math.min") { a.min(b) } else { a.max(b) }));
        }
        if let Some(n) = super::decimal(s.as_bytes()) {
            return Some(scalar(n));
        }
        let name = s.split(['.', '[']).next()?;
        if let Some((_, v)) = self.bindings.iter().find(|(n, _)| n == name) {
            return component(v.clone(), &s[name.len()..]);
        }
        (self.lookup)(s)
    }
    fn bind(&mut self, item: &str) -> Option<()> {
        let (lhs, rhs) = item.split_once('=')?;
        let lhs = lhs.trim_ascii();
        let name = ["var ", "const ", "let "].iter().find_map(|k| lhs.strip_prefix(k)).unwrap_or(lhs).trim_ascii();
        if self.bindings.len() > 12
            || name.is_empty()
            || name.len() > 64
            || name.as_bytes()[0].is_ascii_digit()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || matches!(name, "thisComp" | "thisLayer" | "comp" | "effect" | "transform")
            || self.bindings.iter().any(|(n, _)| n == name)
        {
            return None;
        }
        let v = self.expr(rhs, 0)?;
        self.bindings.push((name.into(), v));
        Some(())
    }
    fn branch(&mut self, s: &str) -> Option<Value> {
        let start = self.bindings.len();
        let mut items = arm(s)?.split(';').map(str::trim_ascii);
        let result = items.next_back()?;
        for item in items {
            self.bind(item)?;
        }
        let value = self.expr(result, 0);
        self.bindings.truncate(start);
        value
    }
    fn run(&mut self, s: &str) -> Option<formula::Motion> {
        if s.len() > 4096 || s.contains("++") || s.contains("--") {
            return None;
        }
        let mut rest = s.trim_ascii().trim_end_matches(';');
        while !rest.trim_ascii().is_empty() {
            rest = rest.trim_ascii();
            if let Some(test) = rest.strip_prefix("if").and_then(|x| x.trim_ascii_start().strip_prefix('(')) {
                let mut level = 0;
                let end = test.find(|c| {
                    match c {
                        '(' => level += 1,
                        ')' => level -= 1,
                        _ => {}
                    }
                    level < 0
                })?;
                let (cond, arms) = (&test[..end], &test[end + 1..]);
                let (yes, no) = arms.split_once("else")?;

                let take = self.condition(cond, 0)?;
                // Only the selected branch contributes dependencies. A
                // hidden branch may divide by zero or refer back to us.
                if arm(yes)?.is_empty() || arm(no)?.is_empty() {
                    return None;
                }
                let Value::Pair([x, y]) = self.branch(if take { yes } else { no })? else {
                    return None;
                };
                return crate::composition::layers::join_positions(&x, &y);
            }
            let (item, next) = rest.split_once(';').unwrap_or((rest, ""));
            rest = next;
            if rest.is_empty() {
                let Value::Pair([x, y]) = self.expr(item, 0)? else {
                    return None;
                };
                return crate::composition::layers::join_positions(&x, &y);
            }
            self.bind(item)?;
        }
        None
    }
}

// Insert a separator only before an unambiguous new declaration or
// assignment. Never split a continuation expression or an indexed value.
fn statements(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for line in s.split(['\n', '\r']).map(str::trim_ascii).filter(|s| !s.is_empty()) {
        let assign = line
            .split_once('=')
            .is_some_and(|(a, b)| !b.starts_with('=') && !a.is_empty() && a.trim_ascii().bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'));
        let declaration = ["var ", "const ", "let "].iter().any(|p| line.starts_with(p));
        if !out.is_empty() {
            out.push(if (assign || declaration) && out.ends_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, ')' | ']')) { ';' } else { ' ' });
        }
        out.push_str(line);
    }
    out
}
// Sample only an isolated layer's own width. An outside reference,
// a nonuniform scale, or a varying clock makes this estimate unavailable.
fn response(body: &str, width: f64, base: [f64; 2], canvas: [u16; 2]) -> Option<[f64; 17]> {
    if [".height", ".top", ".left"].iter().any(|k| body.contains(k))
        || !body.contains("sourceRectAtTime")
        || !body.contains(".width")
        || body.len() > 1024
    {
        return None;
    }
    let mut curve = [0.; 17];
    for (i, sample) in curve.iter_mut().enumerate() {
        let w = width * 2f64.powf((i as f64 - 8.) / 4.);
        let mut eval = Eval {
            bindings: vec![("value".into(), pair(base))],
            budget: 64,
            lookup: |s: &str| {
                match s {
                    "thisComp.width" => return Some(scalar(f64::from(canvas[0]))),
                    "thisComp.height" => return Some(scalar(f64::from(canvas[1]))),
                    _ => {}
                }
                let field = s.strip_prefix("thisLayer.").unwrap_or(s).strip_prefix("sourceRectAtTime(")?;
                let (args, tail) = field.split_once(')')?;
                if !matches!(args.trim_ascii(), "" | "0" | "time" | "time, false" | "time,false") {
                    return None;
                }
                match tail {
                    ".width" => Some(scalar(w)),
                    "" => Some(Value::Box([0., 0., w, 0.])),
                    _ => None,
                }
            },
        };
        let result = eval.run(body)?;
        let [(_, [x, y])] = result.as_slice() else { return None };
        if x != y || !(0.1..=1000.).contains(x) {
            return None;
        }
        *sample = *x;
    }
    let base = curve[8];
    if curve[0] == curve[16] || curve.windows(2).any(|p| p[1] > p[0]) {
        return None;
    }
    Some(curve.map(|v| v / base))
}

pub(super) fn width_response(layer: Layer<'_, '_>, h: &CompHeader) -> Option<[f64; 17]> {
    let PropNode::Property(prop) = layer.properties()?.find(&["ADBE Transform Group", "ADBE Scale"])? else { return None };
    let body = std::str::from_utf8(prop.chunk().child(b"Utf8")?.bytes()?).ok()?;
    if prop.is_animated() || prop.expression_enabled() != Some(true) {
        return None;
    }
    let [x, y, _] = layer.transform(h.width.into(), h.height.into())?.scale_percent.value;
    response(&statements(body), super::super::measure_text(layer)?[2], [x, y], [h.width, h.height])
}

#[test]
fn width_response_requires_monotone_uniform_self_fit() -> Result<(), &'static str> {
    let response = |s, w| response(s, w, [100.; 2], [200, 100]);
    let clamp = response("w=sourceRectAtTime().width; w>thisComp.width ? value*(thisComp.width/w) : value", 100.).ok_or("missing width cap")?;
    assert_eq!([clamp[8], clamp[12], clamp[16]], [1., 1., 0.5]);
    let c = response("w=thisLayer.sourceRectAtTime().width; n=Math.min(100,10000/w); [n,n]", 100.).ok_or("missing curve")?;
    assert_eq!([c[0], c[8], c[12], c[16]], [1., 1., 0.5, 0.25]);
    assert!(response("w=sourceRectAtTime().width;[w,w]", 100.).is_none());
    Ok(())
}
pub(super) fn resolve<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    s: &str,
    base: [f64; 2],
    position: bool,
) -> Option<formula::Motion> {
    resolve_motion(p, layer, h, s, base, position, &[])
}

// A scalar effect may read one component of an explicitly selected
// transform. Resolve that component on the owning composition's clock,
// before returning it to the scalar arithmetic parser. Never substitute
// an initial sample for a time-varying scale.
pub(super) fn scale_operand<'f, 'a>(p: &Project<'f, 'a>, layer: Layer<'f, 'a>, h: &CompHeader, s: &str) -> Result<f64, &'static str> {
    let (comp, pick, tail) = selector(s).ok_or("glow_scale_selector")?;
    let suffix = tail.strip_prefix("transform.").unwrap_or(tail).strip_prefix("scale").ok_or("glow_scale_suffix")?;
    let mut walk = MatteWalk { remaining: 32, ..Default::default() };
    let value = matte_channel(p, layer, h, (comp, pick, suffix, true), &mut walk)?;
    let Value::Scalar(track) = value else { return Err("glow_scale_component") };
    let first = track.first().ok_or("glow_scale_empty")?.1;
    if track.iter().any(|k| k.1 != first) {
        return Err("glow_scale_animated");
    }
    Ok(first)
}

pub(super) fn scalar_terms(body: &str, base: Option<f64>, mut load: impl FnMut(&str) -> Option<f64>) -> Option<f64> {
    let mut eval =
        Eval { bindings: base.map(|v| vec![("value".into(), scalar(v))]).unwrap_or_default(), budget: 64, lookup: |s: &str| load(s).map(scalar) };
    eval.constant(body, 0).filter(|v| v.abs() <= 100_000.)
}

#[test]
fn glow_scale_uses_percent_and_rejects_zero_divisor() {
    let eval = |n| {
        scalar_terms("effect(1)(1) * 100 / transform.scale[0]", None, |s| match s {
            "effect(1)(1)" => Some(8.),
            "transform.scale[0]" => Some(n),
            _ => None,
        })
    };
    assert_eq!(eval(50.), Some(16.));
    assert_eq!(eval(0.), None);
    assert!(scalar_terms("value * transform.scale[0]", Some(3.), |_| None).is_none());
}

fn matte_track(keys: &[(i32, [f64; 2])], same_clock: bool, suffix: &str) -> Result<Value, &'static str> {
    let first = keys.first().ok_or("matte_pos_no_samples")?.1;
    if keys.len() > 512 || keys.windows(2).any(|k| k[0].0 >= k[1].0) || keys.iter().any(|k| k.1.iter().any(|x| !x.is_finite() || x.abs() > 100_000.))
    {
        return Err("matte_pos_invalid_samples");
    }
    let value = if keys.iter().all(|k| k.1 == first) {
        pair(first)
    } else if same_clock {
        animated_pair(keys).ok_or("matte_pos_invalid_samples")?
    } else {
        return Err("matte_pos_cross_clock");
    };
    component(value, suffix.strip_prefix(".value").unwrap_or(suffix)).ok_or("matte_pos_component")
}

// All nested formulas share one lookup budget. A layer's position can
// depend on its own scale, so include the channel in the active path.
#[derive(Default)]
struct MatteWalk {
    // Per-expression only. Resolve a pair once even if its x and y channels
    // are consumed separately. Never share results across source clocks.
    resolved: std::collections::HashMap<(usize, bool, bool), Value>,
    visited: Vec<(u32, bool)>,
    // Only an explicitly requested rectangle geometry pass can follow
    // content properties past their ordinary, nonrecursive reader.
    geometry: Option<Vec<usize>>,
    remaining: usize,
}
impl MatteWalk {
    fn with_shape<T>(&mut self, id: usize, resolve: impl FnOnce(&mut Self) -> Result<T, &'static str>) -> Result<T, &'static str> {
        let path = self.geometry.as_mut().ok_or("matte_shape_formula")?;
        if path.contains(&id) {
            return Err("matte_geometry_cycle");
        }
        if path.len() >= 3 {
            return Err("matte_geometry_depth");
        }
        path.push(id);
        let result = resolve(self);
        self.geometry.as_mut().ok_or("matte_geometry_path")?.pop();
        result
    }
    fn read(&mut self) -> Result<(), &'static str> {
        self.remaining = self.remaining.checked_sub(1).ok_or("matte_ref_budget")?;
        Ok(())
    }
    fn enter<T>(&mut self, id: u32, scale: bool, f: impl FnOnce(&mut Self) -> Result<T, &'static str>) -> Result<T, &'static str> {
        if self.visited.contains(&(id, scale)) {
            return Err("matte_ref_cycle");
        }
        if self.visited.len() >= 5 {
            return Err("matte_ref_depth");
        }
        self.visited.push((id, scale));
        let result = f(self);
        self.visited.pop();
        result
    }
}

fn static_ink_component(tail: &str, measure: impl FnOnce() -> Option<[f64; 4]>) -> Option<Value> {
    let (args, rest) = tail.strip_prefix("sourceRectAtTime")?.trim_ascii_start().strip_prefix('(')?.split_once(')')?;
    let mut args = args.split(',').map(str::trim_ascii);
    let t = args.next()?;
    if t.len() > 128
        || !t.bytes().all(|c| c.is_ascii_alphanumeric() || b"_ .+-*/".contains(&c))
        || !matches!(args.next(), None | Some("false" | "true" | "0" | "1"))
        || args.next().is_some()
    {
        return None;
    }
    component(Value::Box(measure()?), rest.trim_ascii())
}

#[test]
fn point_text_matte_uses_one_box_for_layer_time() {
    let measure = || Some([-1., -4., 60., 10.]);
    assert_eq!(static_ink_component("sourceRectAtTime(time - thisLayer.inPoint, false).width", measure), Some(scalar(60.)));
    assert!(static_ink_component("sourceRectAtTime(call(),true).height", measure).is_none());
    assert!(static_ink_component("sourceRectAtTime(0, false).foo", measure).is_none());
}

// Resolve the parent by its stored layer ID, never by a display name or by
// proximity in the stack. Only direct, local transform reads are supported.
fn parent_index(ids: impl Iterator<Item = Option<u32>>, parent: u32) -> Option<usize> {
    let mut matched = None;
    for (index, id) in ids.take(129).enumerate() {
        if index == 128 || (id? == parent && matched.replace(index + 1).is_some()) {
            return None;
        }
    }
    matched
}

fn parent_pick<'f, 'a>(p: &Project<'f, 'a>, layer: Layer<'f, 'a>) -> Option<Pick<'static>> {
    let info = layer.header()?;
    let parent = info.parent_id?;
    if parent == info.id {
        return None;
    }
    let caller = layer.chunk().as_chunk()?;
    let comp = super::exactly(
        p.all_items()
            .into_iter()
            .filter_map(|item| item.comp())
            .filter(|c| c.layers().take(128).any(|l| l.chunk().as_chunk().is_some_and(|x| std::ptr::eq(x, caller)))),
    )?;
    parent_index(comp.layers().map(|l| l.header().map(|x| x.id)), parent).map(Pick::Index)
}

#[test]
fn transform_parent_requires_one_unambiguous_local_id() {
    assert_eq!(parent_index([Some(39), Some(10), Some(11)].into_iter(), 10), Some(2));
    assert_eq!(parent_index([Some(39), Some(10), Some(10)].into_iter(), 10), None);
    assert_eq!(parent_index([Some(39), None, Some(10)].into_iter(), 10), None);
    assert_eq!(parent_index([Some(39)].into_iter(), 10), None);
    assert_eq!(parent_index((0..129).map(Some), 10), None);
}

fn matte_source<'f, 'a>(p: &Project<'f, 'a>, layer: Layer<'f, 'a>, h: &CompHeader, s: &str, walk: &mut MatteWalk) -> Result<Value, &'static str> {
    walk.read()?;
    if let Some((name, pick, tail)) = selector(s) {
        if name.is_none()
            && pick.is_none()
            && let Some(member) = tail.strip_prefix("parent.")
        {
            let member = member.strip_prefix("transform.").unwrap_or(member);
            for (prefix, scale) in [("position", false), ("scale", true)] {
                if let Some(suffix) = member.strip_prefix(prefix) {
                    let parent = parent_pick(p, layer).ok_or("matte_parent_missing")?;
                    return matte_channel(p, layer, h, (None, Some(parent), suffix, scale), walk);
                }
            }
            return Err("matte_parent_member");
        }
        if name.is_none() && pick.is_none() && tail.starts_with("sourceRectAtTime") && layer.header().is_some_and(|i| i.layer_type == LayerType::Text)
        {
            // A single stored point-text document has one measured box.
            // Sampling time cannot change this partial-preview measurement.
            let result = static_ink_component(tail, || super::super::measure_text(layer));
            if let Some(v) = result {
                return Ok(v);
            }
        }
        if tail.starts_with("content(") {
            if name.is_some() {
                return Err("matte_shape_external_clock");
            }
            return matte_shape(p, layer, h, pick, tail, walk);
        }
        let tail = tail.strip_prefix("transform.").unwrap_or(tail);
        for (prefix, scale) in [("position", false), ("scale", true)] {
            if let Some(suffix) = tail.strip_prefix(prefix) {
                return matte_channel(p, layer, h, (name, pick, suffix, scale), walk);
            }
        }
    }
    match s {
        "thisComp.width" => Ok(scalar(h.width.into())),
        "thisComp.height" => Ok(scalar(h.height.into())),
        _ => source(p, layer, h, s, true, true).or_else(|| matte_reference(p, layer, h, s)).ok_or(if s.contains("sourceRectAtTime") {
            "matte_pos_leader_bounds"
        } else if s.contains("effect(") {
            "matte_pos_leader_control"
        } else if s.contains("scale") {
            "matte_scale_selector"
        } else if s.contains("position") {
            "matte_pos_leader_position"
        } else {
            matte_unknown(s)
        }),
    }
}

// Match only actual contents by one-based index or stored display name.
// Do not infer localized default names from the item's class or ordinal.
fn content_path(mut s: &str) -> Result<(Vec<Pick<'_>>, &str), &'static str> {
    let mut path = Vec::new();
    while let Some(args) = s.strip_prefix("content") {
        if path.len() >= 4 {
            return Err("matte_shape_depth");
        }
        let (pick, rest) = argument(args).ok_or("matte_shape_selector")?;
        path.push(pick);
        s = rest.strip_prefix('.').ok_or("matte_shape_member")?;
    }
    if path.is_empty() {
        return Err("matte_shape_selector");
    }
    Ok((path, s))
}

fn shape_field<'a>(kind: &str, tail: &'a str) -> Result<(&'static str, &'a str, bool), &'static str> {
    let (field, rest) = tail.split_at(tail.find(['.', '[']).unwrap_or(tail.len()));
    let (name, scalar) = match (kind, field) {
        ("ADBE Vector Shape - Rect", "size") => ("ADBE Vector Rect Size", false),
        ("ADBE Vector Shape - Rect", "position") => ("ADBE Vector Rect Position", false),
        ("ADBE Vector Graphic - Stroke", "strokeWidth") => ("ADBE Vector Stroke Width", true),
        ("ADBE Vector Group", "position") => ("ADBE Vector Position", false),
        ("ADBE Vector Group", "anchorPoint") => ("ADBE Vector Anchor", false),
        ("ADBE Vector Group", "scale") => ("ADBE Vector Scale", false),
        ("ADBE Vector Group", "rotation") => ("ADBE Vector Rotation", true),
        _ => return Err("matte_shape_member"),
    };
    let rest = rest.strip_prefix(".value").unwrap_or(rest);
    if !rest.is_empty() && (scalar || !matches!(rest, ".x" | ".y" | "[0]" | "[1]")) {
        return Err("matte_shape_component");
    }
    Ok((name, rest, scalar))
}

fn matte_shape<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    pick: Option<Pick<'_>>,
    tail: &str,
    walk: &mut MatteWalk,
) -> Result<Value, &'static str> {
    let (path, mut member) = content_path(tail)?;
    let (target, _) = owner(p, layer, h, None, pick).ok_or("matte_shape_owner")?;
    let header = target.header().ok_or("matte_shape_header")?;
    if header.layer_type != LayerType::Shape || header.is_three_d() {
        return Err("matte_shape_type");
    }
    if header.stretch_den == 0 || u32::try_from(header.stretch).ok() != Some(header.stretch_den) {
        return Err("matte_shape_clock");
    }
    let delay = crate::composition::graph::timing::ticks(header.start, h.time_base.timescale).map_err(|_| "matte_shape_clock")?;
    let mut node = target.properties().ok_or("matte_shape_properties")?;
    let mut kind = String::new();
    for (depth, selector) in path.into_iter().enumerate() {
        let key = if depth == 0 { "ADBE Root Vectors Group" } else { "ADBE Vectors Group" };
        let Some(PropNode::Group(g)) = node.get(key) else {
            return Err("matte_shape_contents");
        };
        let entries = g.entries();
        if entries.len() > 128 {
            return Err("matte_shape_count");
        }
        let mut found = None;
        let mut unnamed = false;
        for (index, entry) in entries.into_iter().enumerate() {
            let PropNode::Group(child) = entry.node else {
                return Err("matte_shape_structure");
            };
            let name = child.user_name();
            unnamed |= name.is_none();
            if selector.matches(index + 1, name.as_deref()) && found.replace((entry.match_name, child)).is_some() {
                return Err("matte_shape_ambiguous");
            }
        }
        (kind, node) = found.ok_or(match selector {
            Pick::Index(_) => "matte_shape_index",
            Pick::Name(_) if unnamed => "matte_shape_unnamed",
            _ => "matte_shape_name",
        })?;
    }
    if kind == "ADBE Vector Group" {
        member = member.strip_prefix("transform.").ok_or("matte_shape_transform_member")?;
        let Some(PropNode::Group(transform)) = node.get("ADBE Vector Transform Group") else {
            return Err("matte_shape_transform");
        };
        node = transform;
    }
    let (name, suffix, one) = shape_field(&kind, member)?;
    let Some(PropNode::Property(prop)) = node.get(name) else {
        return Err("matte_shape_missing_property");
    };
    if prop.dims() != Some(if one { 1 } else { 2 }) {
        return Err("matte_shape_dimensions");
    }
    if prop.is_animated() && prop.time_scale() != Some(h.time_base.timescale) {
        return Err("matte_shape_key_clock");
    }
    if one {
        let values = if prop.expression_enabled() == Some(true) {
            let body = prop.expression().filter(|s| s.len() <= 4096).ok_or("matte_shape_scalar_formula")?;
            let body = super::alias::expand(&body).ok_or("matte_shape_scalar_alias")?;
            let (r, "") = reference(body.trim_ascii().trim_end_matches(';').trim_ascii_end()).ok_or("matte_shape_scalar_formula")? else {
                return Err("matte_shape_scalar_formula");
            };
            super::read(p, target, h, r).ok_or("matte_shape_scalar_control")?
        } else if prop.is_animated() {
            let mut samples = curves::keys(prop, |v| v.first().copied()).ok_or("matte_shape_scalar_keys")?;
            for (t, _) in &mut samples {
                *t = t.checked_add(delay).ok_or("matte_shape_clock")?;
            }
            samples
        } else {
            vec![(0, prop.static_value().and_then(|v| v.first().copied()).ok_or("matte_shape_scalar_value")?)]
        };
        if values.is_empty()
            || values.len() > 512
            || values.windows(2).any(|w| w[0].0 >= w[1].0)
            || values.iter().any(|(_, v)| !v.is_finite() || v.abs() > 100_000. || (name == "ADBE Vector Stroke Width" && *v < 0.))
        {
            return Err("matte_shape_scalar_bounds");
        }
        return Ok(Value::Scalar(values));
    }
    let xy = |v: &[f64]| Some([*v.first()?, *v.get(1)?]);
    let mut keys = if prop.is_animated() { curves::keys(prop, xy).ok_or("matte_shape_keys")? } else { vec![] };
    shift_position(&mut keys, delay)?;
    let base = if prop.is_animated() {
        keys.first().ok_or("matte_shape_empty")?.1
    } else {
        prop.static_value().and_then(|v| xy(&v)).ok_or("matte_shape_base")?
    };
    if prop.expression_enabled() == Some(true) {
        keys = if let Some(resolved) = super::shape_vector(p, target, h, prop, base, delay, &keys) {
            resolved
        } else {
            geometry_formula(p, target, h, prop, base, &keys, walk)?
        };
    } else if keys.is_empty() {
        keys.push((0, base));
    }
    if name == "ADBE Vector Rect Size" && keys.iter().any(|k| k.1.iter().any(|n| !(0.0..=16384.).contains(n))) {
        return Err("matte_shape_size");
    }
    matte_track(&keys, true, suffix)
}

pub(in crate::composition) fn rectangle_formula<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    prop: craft_aep::Property<'f, 'a>,
    base: [f64; 2],
    keys: &[(i32, [f64; 2])],
) -> Result<formula::Motion, &'static str> {
    let mut walk = MatteWalk { remaining: 32, geometry: Some(Vec::new()), ..Default::default() };
    geometry_formula(p, layer, h, prop, base, keys, &mut walk)
}

fn geometry_formula<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    prop: craft_aep::Property<'f, 'a>,
    base: [f64; 2],
    keys: &[(i32, [f64; 2])],
    walk: &mut MatteWalk,
) -> Result<formula::Motion, &'static str> {
    if walk.geometry.is_none() {
        return Err("matte_shape_formula");
    }
    if !formula::zero_clock(h) || prop.expression_enabled() != Some(true) || prop.is_animated() == keys.is_empty() {
        return Err("matte_geometry_clock");
    }
    let id = std::ptr::from_ref(prop.chunk().as_chunk().ok_or("matte_geometry_source")?).addr();
    let raw = prop.expression().filter(|s| s.len() <= 4096).ok_or("matte_geometry_body")?;
    let body = super::alias::expand(&raw).ok_or("matte_geometry_alias")?;
    let value = if keys.is_empty() { pair(base) } else { animated_pair(keys).ok_or("matte_geometry_keys")? };
    walk.with_shape(id, |walk| {
        let mut failure = "matte_geometry_formula";
        let mut eval = Eval {
            budget: 64,
            bindings: vec![("value".into(), value)],
            lookup: |s: &str| match matte_source(p, layer, h, s, walk) {
                Ok(v) => Some(v),
                Err(tag) => {
                    failure = tag;
                    None
                }
            },
        };
        let result = eval.run(&statements(&body));
        result.ok_or(failure)
    })
}

#[test]
fn rectangle_formulas_are_local_bounded_and_cycle_checked() -> Result<(), &'static str> {
    let mut walk = MatteWalk::default();
    assert_eq!(walk.with_shape(1, |_| Ok(())), Err("matte_shape_formula"));
    walk.geometry = Some(Vec::new());
    assert_eq!(walk.with_shape(1, |w| w.with_shape(2, |w| w.with_shape(1, |_| Ok(())))), Err("matte_geometry_cycle"));
    assert_eq!(walk.with_shape(1, |w| w.with_shape(2, |w| w.with_shape(3, |w| w.with_shape(4, |_| Ok(()))))), Err("matte_geometry_depth"));
    let size = walk.with_shape(1, |w| w.with_shape(2, |_| Ok(pair([200., 40.]))))?;
    let mut eval = Eval { budget: 64, bindings: vec![("size".into(), size)], lookup: |_: &str| None };
    assert_eq!(eval.run("[size[0]/2,-size[1]/2]"), Some(vec![(0, [100., -20.])]));
    assert_eq!(walk.geometry, Some(vec![]));
    Ok(())
}

#[test]
fn matte_shape_selectors_require_literal_members_and_bounded_depth() -> Result<(), &'static str> {
    let (path, tail) = content_path("content('Box').content(2).size.value[0]")?;
    assert_eq!(path, [Pick::Name("Box"), Pick::Index(2)]);
    assert_eq!(shape_field("ADBE Vector Shape - Rect", tail)?, ("ADBE Vector Rect Size", "[0]", false));
    assert_eq!(shape_field("ADBE Vector Graphic - Stroke", "strokeWidth.value")?, ("ADBE Vector Stroke Width", "", true));
    assert!(shape_field("ADBE Vector Group", "position.valueAtTime(0)").is_err());
    assert!(shape_field("ADBE Vector Shape - Rect", "strokeWidth").is_err());
    assert!(content_path("content(index).position").is_err());
    assert!(content_path("content(1).content(2).content(3).content(4).content(5).size").is_err());
    Ok(())
}

// Categorize an unsupported term without exposing any source or selector text.
fn matte_unknown(s: &str) -> &'static str {
    let Some((_, _, tail)) = selector(s) else {
        return "matte_selector_dynamic";
    };
    let tail = tail.strip_prefix("transform.").unwrap_or(tail);
    match tail.split(['.', '(', '[']).next().unwrap_or_default() {
        "width" | "height" => "matte_extent",
        "anchorPoint" => "matte_anchor_expr",
        "source" | "sourceText" | "text" => "matte_source_property",
        "opacity" | "rotation" => "matte_scalar_transform",
        "inPoint" | "outPoint" | "startTime" | "time" | "timeRemap" => "matte_time",
        "index" => "matte_index",
        "toComp" | "fromComp" | "toWorld" | "fromWorld" => "matte_space_transform",
        "parent" => "matte_parent_selector",
        "content" => "matte_shape_property",
        "Math" | "linear" | "ease" | "clamp" | "length" | "wiggle" => "matte_builtin",
        "thisComp" | "comp" => "matte_comp_reference",
        _ if tail.contains('(') => "matte_unknown_call",
        _ if tail.contains('.') => "matte_unknown_member",
        _ => "matte_unknown_identifier",
    }
}

fn matte_channel<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    (name, pick, suffix, scale): (Option<&str>, Option<Pick<'_>>, &str, bool),
    walk: &mut MatteWalk,
) -> Result<Value, &'static str> {
    let caller = layer.chunk().as_chunk().ok_or("matte_pos_caller")?;
    let contains = |c: &craft_aep::Comp<'f, 'a>| c.layers().take(128).any(|l| l.chunk().as_chunk().is_some_and(|x| std::ptr::eq(x, caller)));
    let comp = super::exactly(p.all_items().into_iter().filter_map(|item| item.comp()).filter(|c| match name {
        Some(n) => c.name().as_deref() == Some(n),
        None => contains(c),
    }))
    .ok_or("matte_pos_composition")?;
    if comp.layers().take(129).count() > 128 {
        return Err("matte_pos_layer_limit");
    }
    let same = contains(&comp);
    if !walk.visited.is_empty() && !same {
        return Err("matte_pos_sibling_clock");
    }
    let src = comp.header().ok_or("matte_pos_header")?;
    if !formula::zero_clock(&src) || src.time_base != h.time_base {
        return Err("matte_pos_clock");
    }
    let target = if let Some(pick) = pick {
        super::selected_layer(p, &comp, pick).map_err(|reason| match reason {
            "color_layer_ambiguous" => "matte_pos_ambiguous",
            _ => "matte_pos_missing",
        })?
    } else {
        layer
    };
    if !scale && walk.visited.is_empty() && std::ptr::eq(target.chunk().as_chunk().ok_or("matte_pos_target")?, caller) {
        return Err("matte_pos_self");
    }
    let info = target.header().ok_or("matte_pos_target")?;
    if info.is_three_d() || !matches!(info.layer_type, LayerType::Av | LayerType::Shape | LayerType::Text) {
        return Err("matte_pos_dimension");
    }
    let key = (std::ptr::from_ref(target.chunk().as_chunk().ok_or("matte_pos_target")?).addr(), scale, same);
    let value = if let Some(value) = walk.resolved.get(&key) {
        value.clone()
    } else {
        let value = walk.enter(info.id, scale, |walk| matte_target(p, target, &src, (same, "", scale), walk))?;
        if walk.resolved.len() >= 16 {
            return Err("matte_channel_budget");
        }
        walk.resolved.insert(key, value.clone());
        value
    };
    component(value, suffix.strip_prefix(".value").unwrap_or(suffix)).ok_or(if scale { "matte_scale_component" } else { "matte_pos_component" })
}

// Reuse the same channel clocks, key shifting and dependency budget as
// mattes. Seed the root before the first lookup to reject indirect cycles.
pub(super) fn transform_chain<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    scale: bool,
) -> Result<formula::Motion, &'static str> {
    let info = layer.header().ok_or("transform_chain_layer")?;
    if info.is_three_d() || !matches!(info.layer_type, LayerType::Av | LayerType::Shape | LayerType::Text) {
        return Err("transform_chain_dimension");
    }
    let mut walk = MatteWalk { remaining: 64, ..Default::default() };
    let result = walk.enter(info.id, scale, |walk| matte_target(p, layer, h, (true, "", scale), walk));
    chain_motion(result)
}

fn chain_motion(result: Result<Value, &'static str>) -> Result<formula::Motion, &'static str> {
    let Value::Pair([x, y]) = result.map_err(|reason| match reason {
        "matte_ref_cycle" | "matte_pos_self" => "transform_chain_cycle",
        "matte_ref_budget" | "matte_ref_depth" | "matte_channel_budget" => "transform_chain_limit",
        "matte_pos_leader_bounds" | "matte_scale_bounds" => "transform_chain_bounds",
        "matte_pos_leader_control" | "matte_scale_control" => "transform_chain_control",
        "matte_pos_key_clock" | "matte_pos_clock" | "matte_pos_sibling_clock" | "matte_pos_split_clock" => "transform_chain_clock",
        "matte_pos_leader_syntax" | "matte_scale_syntax" => "transform_chain_syntax",
        "matte_pos_missing" | "matte_pos_ambiguous" | "matte_parent_missing" => "transform_chain_target",
        _ => "transform_chain_unsupported",
    })?
    else {
        return Err("transform_chain_dimension");
    };
    crate::composition::layers::join_positions(&x, &y).ok_or("transform_chain_keys")
}

#[test]
fn transform_chain_preserves_key_clock_and_rejects_recursion() {
    let keys = [(-12, [35., 90.]), (21, [25., 12.])];
    assert_eq!(chain_motion(matte_track(&keys, true, "")), Ok(keys.to_vec()));
    assert_eq!(chain_motion(matte_track(&[(8, [10., 2.])], true, "")), Ok(vec![(0, [10., 2.])]));
    assert_eq!(chain_motion(Ok(scalar(1.))), Err("transform_chain_dimension"));
    let mut walk = MatteWalk { remaining: 64, ..Default::default() };
    let result = walk.enter(8, true, |w| w.enter(4, false, |w| w.enter(8, true, |_| Ok(pair([1., 2.])))));
    assert_eq!(chain_motion(result), Err("transform_chain_cycle"));
}

fn matte_target<'f, 'a>(
    p: &Project<'f, 'a>,
    target: Layer<'f, 'a>,
    src: &CompHeader,
    (same, suffix, scale): (bool, &str, bool),
    walk: &mut MatteWalk,
) -> Result<Value, &'static str> {
    let info = target.header().ok_or("matte_pos_target")?;
    let props = target.properties().ok_or("matte_pos_properties")?;
    let axes = ["ADBE Position_0", "ADBE Position_1"].map(|name| props.find(&["ADBE Transform Group", name]));
    let tr = target.transform(src.width.into(), src.height.into()).ok_or("matte_pos_transform")?;
    let channel = if scale { tr.scale_percent } else { tr.position };
    let base = [channel.value[0], channel.value[1]];
    let prop = match props.find(&["ADBE Transform Group", if scale { "ADBE Scale" } else { "ADBE Position" }]) {
        Some(PropNode::Property(v)) => Some(v),
        None => None,
        _ => return Err("matte_pos_property"),
    };
    let active = prop.is_some_and(|p| p.expression_enabled() == Some(true));
    let mut keys = match channel.source {
        ValueSource::Default | ValueSource::Stored => vec![],
        ValueSource::Keyframed => {
            let prop = prop.ok_or("matte_pos_missing_keys")?;
            if prop.time_scale() != Some(src.time_base.timescale)
                || info.stretch_den == 0
                || u32::try_from(info.stretch).ok() != Some(info.stretch_den)
            {
                return Err("matte_pos_key_clock");
            }
            let unit = if scale { 100. } else { 1. };
            let track = curves::keys(prop, |v| Some([*v.first()? * unit, *v.get(1)? * unit])).ok_or(if scale {
                "matte_scale_keys"
            } else {
                "matte_pos_keys"
            })?;
            if track.is_empty() {
                return Err("matte_pos_missing_keys");
            }
            track
        }
        _ => return Err(if scale { "matte_scale_unreadable" } else { "matte_pos_unreadable" }),
    };
    if !scale && axes.iter().any(Option::is_some) {
        let [Some(PropNode::Property(x)), Some(PropNode::Property(y))] = axes else {
            return Err("matte_pos_split_missing");
        };
        if [x, y].iter().any(|p| p.dims() != Some(1)) {
            return Err("matte_pos_split_dimension");
        }
        if [x, y].iter().any(|p| p.expression_enabled() == Some(true)) {
            return Err("matte_pos_split_formula");
        }
        let followers = usize::from(x.is_animated()) + usize::from(y.is_animated());
        if active {
            if [x, y].iter().any(|p| p.chunk().child(b"cdat").is_some() && p.static_value().is_none()) {
                return Err("matte_pos_leader_axis_record");
            }
            validate_leader(followers, [x, y].map(|p| p.static_value().and_then(|v| v.first().copied())))?;
        } else if followers == 0 {
            let scalar = |p: craft_aep::Property<'_, '_>| p.static_value().and_then(|v| v.first().copied()).ok_or("matte_pos_split_static");
            let point = [scalar(x)?, scalar(y)?];
            if keys.iter().any(|k| k.1 != point) {
                return Err("matte_pos_split_conflict");
            }
            return matte_track(&[(0, point)], same, suffix);
        } else {
            if info.stretch_den == 0 || u32::try_from(info.stretch).ok() != Some(info.stretch_den) {
                return Err("matte_pos_split_clock");
            }
            // position_count verifies the common axis clock, joins independent
            // time grids and refuses a conflict with the spatial leader.
            let expected = followers + usize::from(!keys.is_empty());
            if crate::composition::layers::position_count(target, src.time_base.timescale, &mut keys) != expected {
                return Err("matte_pos_split_join");
            }
        }
    }
    if !keys.is_empty() {
        let start = crate::composition::graph::timing::ticks(info.start, src.time_base.timescale).map_err(|_| "matte_pos_key_clock")?;
        shift_position(&mut keys, start)?;
    }
    if let Some(prop) = prop.filter(|v| v.expression_enabled() == Some(true)) {
        if !matches!(prop.dims(), Some(2 | 3)) || !base.iter().all(|n| n.abs() <= 100_000.) {
            return Err("matte_pos_leader_input");
        }
        let raw = prop.expression().filter(|s| !s.trim_ascii().is_empty() && s.len() <= 4096).ok_or(if scale {
            "matte_scale_body"
        } else {
            "matte_pos_leader_body"
        })?;
        let body = super::alias::expand(&raw).ok_or(if scale { "matte_scale_alias" } else { "matte_pos_leader_alias" })?;
        let value = if keys.is_empty() { pair(base) } else { animated_pair(&keys).ok_or("matte_pos_leader_keys")? };
        let mut reason = if scale { "matte_scale_syntax" } else { "matte_pos_leader_syntax" };
        let mut eval = Eval {
            bindings: vec![("value".into(), value)],
            budget: 64,
            lookup: |s: &str| match matte_source(p, target, src, s, walk) {
                Ok(v) => Some(v),
                Err(code) => {
                    reason = if scale {
                        match code {
                            "matte_pos_leader_bounds" => "matte_scale_bounds",
                            "matte_pos_leader_control" => "matte_scale_control",
                            "matte_pos_leader_unknown" => "matte_scale_reference",
                            _ => code,
                        }
                    } else {
                        code
                    };
                    None
                }
            },
        };
        let literal = if keys.is_empty() || !body.contains("value") { formula::position(&body, base, src) } else { None };
        keys = literal
            .or_else(|| eval.run(&statements(&body)))
            .or_else(|| {
                // Only retry a local, same-clock transform. Bind ordinals to authored
                // keys, never to the denser sampled curve or to another layer's keys.
                if !same || info.stretch_den == 0 || u32::try_from(info.stretch).ok()? != info.stretch_den {
                    return None;
                }
                let delay = crate::composition::graph::timing::ticks(info.start, src.time_base.timescale).ok()?;
                let unit = if scale { 100. } else { 1. };
                let resolved = super::shape_body(&body, prop, target, src, delay, Some(unit))?;
                if resolved == body || (!keys.is_empty() && resolved.contains("value")) {
                    return None;
                }
                formula::position(&resolved, base, src)
            })
            .ok_or(reason)?;
    } else if keys.is_empty() {
        keys.push((0, base));
    }
    if scale && keys.iter().any(|(_, xy)| xy.iter().any(|n| !n.is_finite() || n.abs() > 1000.)) {
        return Err("matte_scale_range");
    }
    matte_track(&keys, same, suffix).map_err(|reason| match (scale, reason) {
        (true, "matte_pos_component") => "matte_scale_component",
        (true, "matte_pos_cross_clock") => "matte_scale_cross_clock",
        _ => reason,
    })
}

#[test]
fn matte_walk_bounds_shared_references_and_separates_scale_from_position() -> Result<(), &'static str> {
    let mut walk = MatteWalk { remaining: 16, ..Default::default() };
    let result = walk.enter(1, false, |walk| walk.enter(1, true, |walk| walk.enter(2, false, |walk| walk.enter(1, false, |_| Ok(())))));
    assert_eq!(result, Err("matte_ref_cycle"));
    assert!(walk.visited.is_empty());
    fn chain(walk: &mut MatteWalk, depth: u32) -> Result<(), &'static str> {
        if depth == 0 {
            return Ok(());
        }
        walk.enter(depth, false, |walk| chain(walk, depth - 1))
    }
    chain(&mut walk, 5)?;
    assert_eq!(chain(&mut walk, 6), Err("matte_ref_depth"));
    for _ in 0..16 {
        walk.enter(3, true, |walk| walk.read())?;
    }
    assert_eq!(walk.read(), Err("matte_ref_budget"));
    assert!(walk.visited.is_empty());
    Ok(())
}

fn validate_leader(followers: usize, values: [Option<f64>; 2]) -> Result<(), &'static str> {
    if followers != 0 {
        return Err("matte_pos_leader_axis_keys");
    }
    // The enabled leader owns 'value'. Empty, inactive followers may
    // have no cdat at all; never synthesize coordinates from them.
    if values.into_iter().flatten().any(|n| !n.is_finite() || n.abs() > 100_000.) {
        return Err("matte_pos_leader_axis_invalid");
    }
    Ok(())
}

#[test]
fn matte_leader_formula_keeps_its_own_base_and_sibling_time_grid() -> Result<(), &'static str> {
    validate_leader(0, [None, Some(20.)])?;
    assert!(validate_leader(1, [None, None]).is_err());
    assert!(validate_leader(0, [Some(f64::NAN), None]).is_err());
    let mut eval = Eval {
        bindings: vec![("value".into(), pair([30., 50.]))],
        budget: 64,
        lookup: |s: &str| {
            if s != "thisComp.layer(2).position" {
                return None;
            }
            matte_track(&[(0, [1., 5.]), (20, [3., 8.])], true, "").ok()
        },
    };
    assert_eq!(eval.run("value+thisComp.layer(2).position"), Some(vec![(0, [31., 55.]), (20, [33., 58.])]));
    assert!(eval.run("value+thisComp.layer(3).position").is_none());
    Ok(())
}

fn shift_position(keys: &mut [(i32, [f64; 2])], start: i32) -> Result<(), &'static str> {
    for (t, _) in keys {
        *t = t.checked_add(start).ok_or("matte_pos_key_clock")?;
    }
    Ok(())
}

#[test]
fn split_matte_position_joins_independent_axes_before_applying_start() -> Result<(), &'static str> {
    let mut keys = crate::composition::layers::join_positions(&[(0, 5.), (10, 15.)], &[(0, 1.), (5, 11.)]).ok_or("missing pair")?;
    shift_position(&mut keys, 20)?;
    assert_eq!(keys, [(20, [5., 1.]), (25, [10., 11.]), (30, [15., 11.])]);
    assert_eq!(matte_track(&keys, true, "[0]"), Ok(Value::Scalar(vec![(20, 5.), (25, 10.), (30, 15.)])));
    assert_eq!(matte_track(&keys, false, ""), Err("matte_pos_cross_clock"));
    assert_eq!(shift_position(&mut keys, i32::MAX), Err("matte_pos_key_clock"));
    Ok(())
}

#[test]
fn matte_position_references_port_only_constant_pairs_between_clocks() {
    let fixed = [(0, [8., 20.]), (30, [8., 20.])];
    let motion = [(0, [8., 20.]), (30, [30., 40.])];
    assert_eq!(matte_track(&fixed, false, ""), Ok(pair([8., 20.])));
    assert_eq!(matte_track(&fixed, false, ".value[1]"), Ok(scalar(20.)));
    assert_eq!(matte_track(&motion, false, ""), Err("matte_pos_cross_clock"));
    assert_eq!(matte_track(&motion, true, ".x"), Ok(Value::Scalar(vec![(0, 8.), (30, 30.)])));
    assert_eq!(matte_track(&motion, true, ".valueAtTime(2)"), Err("matte_pos_component"));
    assert_eq!(matte_track(&[(0, [0.; 2]), (0, [1.; 2])], true, ""), Err("matte_pos_invalid_samples"));
}

fn matte_reference<'f, 'a>(p: &Project<'f, 'a>, layer: Layer<'f, 'a>, h: &CompHeader, token: &str) -> Option<Value> {
    let (comp, pick, tail) = selector(token)?;
    let (target, [w, height]) = owner(p, layer, h, comp, pick)?;
    let info = target.header()?;
    if info.is_three_d() {
        return None;
    }
    if matches!(tail, "width" | "height") && info.layer_type == LayerType::Av {
        let (x, y) = p.layer_source_size(&target)?;
        return (x > 0 && y > 0).then(|| scalar(if tail == "width" { x.into() } else { y.into() }));
    }
    let tail = tail.strip_prefix("transform.").unwrap_or(tail);
    let tr = target.transform(w, height)?;
    let props = target.properties()?;
    if let Some(rest) = tail.strip_prefix("anchorPoint") {
        if !matches!(tr.anchor_fraction.source, ValueSource::Default | ValueSource::Stored) {
            return None;
        }
        match props.find(&["ADBE Transform Group", "ADBE Anchor Point"]) {
            None => (),
            Some(PropNode::Property(a)) if !a.is_animated() && a.expression_enabled() != Some(true) => (),
            _ => return None,
        }
        let a = match info.layer_type {
            LayerType::Av => {
                let (x, y) = p.layer_source_size(&target)?;
                tr.anchor_px(x.into(), y.into())
            }
            LayerType::Text | LayerType::Shape => tr.text_anchor_px(),
            _ => return None,
        };
        return component(pair([a[0], a[1]]), rest.strip_prefix(".value").unwrap_or(rest));
    }
    None
}

pub(in crate::composition) fn matte_position<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    src: &str,
    base: [f64; 2],
    tags: &mut Vec<&'static str>,
) -> Option<formula::Motion> {
    if src.len() > 4096 || !formula::zero_clock(h) {
        return None;
    }
    let body = super::alias::expand(src)?;
    let mut walk = MatteWalk { remaining: 64, ..Default::default() };
    let mut eval = Eval {
        bindings: vec![("value".into(), pair(base))],
        budget: 64,
        lookup: |s: &str| {
            let result = match matte_source(p, layer, h, s, &mut walk) {
                Ok(value) => Some(value),
                Err(reason) => {
                    if !tags.contains(&reason) {
                        tags.push(reason);
                    }
                    None
                }
            };
            if result.is_none() {
                let tag = if s.contains("anchorPoint") {
                    "matte_ref_anchor"
                } else if s.contains("position") {
                    "matte_ref_position"
                } else if s.contains("scale") {
                    "matte_ref_scale"
                } else if s.contains("effect(") {
                    "matte_ref_control"
                } else if s.contains("layer(") {
                    "matte_ref_layer"
                } else if s.contains("time") {
                    "matte_ref_clock"
                } else {
                    "matte_ref_other"
                };
                if !tags.contains(&tag) {
                    tags.push(tag);
                }
            }
            result
        },
    };
    eval.run(&statements(&body))
}

#[test]
fn matte_position_combines_anchor_and_referenced_width() {
    let mut eval = Eval {
        bindings: vec![("value".into(), pair([160., 120.]))],
        budget: 64,
        lookup: |s: &str| match s {
            "thisLayer.anchorPoint" => Some(pair([25., 10.])),
            "thisLayer.width" => Some(scalar(160.)),
            _ => None,
        },
    };
    assert_eq!(eval.run(&statements("a=thisLayer.anchorPoint\nw=thisLayer.width; value-a+[w/2,0]")), Some(vec![(0, [215., 110.])]));
    assert!(eval.run("value+unknownLayer.position").is_none());
}

// Only failure categories leave this bounded evaluator, never selectors,
// measurements, identifiers or expression text.
pub(in crate::composition) fn trace_rect<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    src: &str,
    tags: &mut std::collections::BTreeSet<&'static str>,
) {
    let Some(body) = super::alias::expand(src) else {
        tags.insert("rect_alias_blocked");
        return;
    };
    if body.contains("//") || body.contains("/*") {
        tags.insert("rect_comment");
    }
    if body.contains('\n') || body.contains('\r') {
        tags.insert("rect_lines");
    }
    let mut n = 0;
    let mut eval = Eval {
        bindings: vec![],
        budget: 64,
        lookup: |s: &str| {
            n += 1;
            if n > 8 {
                tags.insert("rect_lookup_limit");
                return None;
            }
            let value = source(p, layer, h, s, true, true);
            if value.is_none() && s.contains("sourceRectAtTime") {
                tags.insert(match selector(s) {
                    None => "rect_bad_selector",
                    Some((comp, pick, tail)) => match owner(p, layer, h, comp, pick) {
                        None => "rect_bad_owner",
                        Some((_, _)) if !tail.starts_with("sourceRectAtTime") => "rect_bad_tail",
                        Some((l, _)) if l.text_document_count() != 1 => "rect_non_text",
                        Some((l, _)) if super::super::measure_text(l).is_none() => "rect_measurer",
                        _ => "rect_args",
                    },
                });
            }
            let tag = match (value.is_some(), s.contains("sourceRectAtTime"), s.contains("scale")) {
                (true, true, _) => "rect_metrics_ok",
                (false, true, _) => "rect_metrics_blocked",
                (true, _, true) => "rect_scale_ok",
                (false, _, true) => "rect_scale_blocked",
                (true, _, _) => "rect_reference_ok",
                (false, _, _) => "rect_reference_blocked",
            };
            tags.insert(tag);
            value
        },
    };
    let passed = eval.run(&statements(&body)).is_some();
    tags.insert(if passed { "rect_pair_ok" } else { "rect_pair_blocked" });
}

fn animated_pair(keys: &[(i32, [f64; 2])]) -> Option<Value> {
    if keys.is_empty() || keys.len() > 512 || keys.windows(2).any(|w| w[0].0 >= w[1].0) {
        return None;
    }
    Some(Value::Pair(std::array::from_fn(|i| keys.iter().map(|(t, v)| (*t, v[i])).collect())))
}

#[test]
fn local_position_preserves_animated_size_components() -> Result<(), &'static str> {
    let v = animated_pair(&[(0, [40., 80.]), (60, [80., 10.])]).ok_or("bad base")?;
    let mut eval = Eval { bindings: vec![("value".into(), v)], budget: 64, lookup: |_: &str| None };
    assert_eq!(eval.run("[value[0]*2,value[1]+5]"), Some(vec![(0, [80., 85.]), (60, [160., 15.])]));
    assert!(animated_pair(&[(12, [0., 1.]), (12, [2., 3.])]).is_none());
    Ok(())
}

pub(super) fn resolve_motion<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    s: &str,
    base: [f64; 2],
    position: bool,
    keys: &[(i32, [f64; 2])],
) -> Option<formula::Motion> {
    let mut count = 0;
    let shape = layer.header()?.layer_type == LayerType::Shape;
    let value = if keys.is_empty() { pair(base) } else { animated_pair(keys)? };
    let mut eval = Eval {
        bindings: vec![("value".into(), value)],
        budget: 64,
        lookup: |s: &str| {
            count += 1;
            if count > 8 {
                return None;
            }
            match s {
                "thisComp.width" => Some(scalar(h.width.into())),
                "thisComp.height" => Some(scalar(h.height.into())),
                _ => source(p, layer, h, s, position, shape),
            }
        },
    };
    if shape { eval.run(&statements(s)) } else { eval.run(s) }
}

// Diagnostic hints only. Never infer a binding from a substring in a quoted
// selector. A sibling is reported only after resolving the exact text layer.
fn metric_tags(
    mut s: &str,
    position: bool,
    mut resolve: impl FnMut(Option<&str>, Option<Pick<'_>>) -> Option<&'static str>,
    out: &mut std::collections::BTreeSet<&'static str>,
) -> Option<()> {
    let mut limit = 8;
    let mut found = false;
    let mut division = false;
    let mut translation = false;
    let mut width = false;
    let mut height = false;
    let mut sources = std::collections::BTreeSet::new();
    let mut last = None;
    while !s.is_empty() {
        if let Some(rest) = s.strip_prefix("//") {
            s = &rest[rest.find(['\n', '\r']).unwrap_or(rest.len())..];
            continue;
        }
        if let Some(rest) = s.strip_prefix("/*") {
            s = rest.split_once("*/")?.1;
            continue;
        }
        let first = s.as_bytes()[0];
        if matches!(first, b'\'' | b'"' | b'\x60') {
            let end = s[1..].bytes().position(|c| c == first)?;
            if s[1..end + 1].contains('\\') {
                return None;
            }
            s = &s[end + 2..];
            last = Some(first);
            continue;
        }
        if first.is_ascii_whitespace() {
            s = &s[1..];
            continue;
        }
        let len = s.bytes().take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$')).count();
        if len == 0 {
            division |= first == b'/';
            translation |= matches!(first, b'+' | b'-');
            last = Some(first);
            s = &s[s.chars().next()?.len_utf8()..];
            continue;
        }
        let (token, tail) = s.split_at(len);
        width |= last == Some(b'.') && token == "width";
        height |= last == Some(b'.') && token == "height";
        let query = |t: &str| t.trim_ascii_start().strip_prefix("sourceRectAtTime").is_some_and(|x| x.trim_ascii_start().starts_with('('));
        if token == "sourceRectAtTime" && tail.trim_ascii_start().starts_with('(') {
            found = true;
        }
        let owner = if last == Some(b'.') {
            None
        } else if (token == "sourceRectAtTime" && query(s)) || (token == "thisLayer" && tail.strip_prefix('.').is_some_and(query)) {
            Some((None, None))
        } else if token == "thisComp" || token == "comp" {
            (|| {
                let (comp, rest) = if token == "comp" {
                    let (Pick::Name(n), rest) = argument(tail)? else {
                        return None;
                    };
                    (Some(n), rest)
                } else {
                    (None, tail)
                };
                let (pick, rest) = argument(rest.strip_prefix(".layer")?)?;
                query(rest.strip_prefix('.')?).then_some((comp, Some(pick)))
            })()
        } else {
            None
        };
        if let Some((name, pick)) = owner {
            if limit == 0 {
                return None;
            }
            limit -= 1;
            if let Some(kind) = resolve(name, pick) {
                sources.insert(kind);
            }
        }
        last = Some(first);
        s = tail;
    }
    if found {
        out.insert(if position { "position_rect" } else { "scale_rect" });
        if width {
            out.insert(if position { "position_rect_width" } else { "scale_rect_width" });
        }
        if height {
            out.insert(if position { "position_rect_height" } else { "scale_rect_height" });
        }
        if division {
            out.insert(if position { "position_rect_division" } else { "scale_rect_division" });
        }
        if translation {
            out.insert(if position { "position_rect_offset" } else { "scale_rect_offset" });
        }
        out.extend(sources);
    }
    Some(())
}

pub(super) fn diagnostics<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    position: bool,
    scan: &mut super::Inspection,
) -> Option<()> {
    let name = if position { "ADBE Position" } else { "ADBE Scale" };
    let PropNode::Property(prop) = layer.properties()?.find(&["ADBE Transform Group", name])? else {
        return None;
    };
    if prop.expression_enabled() != Some(true) {
        return None;
    }
    let raw = prop.chunk().child(b"Utf8")?.bytes()?;
    if raw.len() > 4096 {
        return None;
    }
    let body = std::str::from_utf8(raw).ok()?;
    if !position && body.contains("sourceRectAtTime") && layer.source_text_property().is_some_and(|t| t.expression_enabled() == Some(true)) {
        scan.fx_channels.insert("scale_text_expression");
    }
    let expanded = super::alias::expand(body);
    metric_tags(
        expanded.as_deref().unwrap_or(body),
        position,
        |comp, pick| {
            let (other, _) = owner(p, layer, h, comp, pick)?;
            let same = std::ptr::eq(layer.chunk().as_chunk()?, other.chunk().as_chunk()?);
            Some(match (position, same, other.header()?.layer_type) {
                (true, true, LayerType::Text) => "position_rect_self",
                (true, false, LayerType::Text) => "position_rect_other_text",
                (false, true, LayerType::Text) => "scale_rect_self",
                (false, false, LayerType::Text) => "scale_rect_other_text",
                (true, _, _) => "position_rect_nontext",
                (false, _, _) => "scale_rect_nontext",
            })
        },
        &mut scan.fx_channels,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn multiline_bounds_with_numeric_sample() {
        let mut eval = Eval { bindings: vec![], budget: 64, lookup: |_: &str| None };
        assert_eq!(eval.run(&statements("a=10\r\nb=2;\n[a*b,\n a]")), Some(vec![(0, [20., 10.])]));
        assert_eq!(text_rect(&["2.5", "false"], None, || Some([1.; 4])), Some([1.; 4]));
    }
    #[test]
    fn measured_shape_uses_resolved_scale_per_axis() -> Result<(), &'static str> {
        let mut scale = Eval { budget: 64, bindings: vec![("r".into(), Value::Box([0., 0., 200., 40.]))], lookup: |_: &str| None };
        let keys = scale.run("s=10000/r.width;[s,s]").ok_or("scale")?;
        let mut shape =
            Eval { budget: 64, bindings: vec![("r".into(), Value::Box([0., 0., 200., 40.])), ("s".into(), pair(keys[0].1))], lookup: |_: &str| None };
        assert_eq!(shape.run("[r.width*s[0]/100,r.height*s[1]/100]"), Some(vec![(0, [100., 20.])]));
        Ok(())
    }
    #[test]
    fn signed_bounds_allow_mirrored_insets_without_changing_operator_order() {
        let mut e = Eval { budget: 64, bindings: vec![("r".into(), Value::Box([-12., -7.25, 90., 26.]))], lookup: |_: &str| None };
        assert_eq!(e.run("[r.width+2 * -r.left,Math.ceil(Math.abs(r.top))+r.height]"), Some(vec![(0, [114., 34.])]));
        assert_eq!(e.run("-[r.left,r.top]"), Some(vec![(0, [12., 7.25])]));
        assert!(e.run("[r.width/0,4]").is_none());
    }
    #[test]
    fn width_branch_locals_are_isolated() {
        let mut e = Eval { budget: 64, bindings: vec![], lookup: |_: &str| None };
        assert_eq!(e.run("w=240; if (w>100) {r=Math.round(100/w*100); [r,r]} else {r=100;[r,r]}"), Some(vec![(0, [42., 42.])]));
        assert_eq!(e.bindings.len(), 1);
    }
    #[test]
    fn rounded_fit_uses_js_ties_and_nested_condition() {
        let mut e = Eval { budget: 64, bindings: vec![], lookup: |_: &str| None };
        assert_eq!(
            e.run("w=200; n=Math.round(10100/w); if (Math.round(w)>100) {[n, Math.round(-1.5)];} else {[100,100];}"),
            Some(vec![(0, [51., -1.])])
        );
        assert!(e.run("Math.round(1/0)").is_none());
    }
    #[test]
    fn conditional_dependencies_are_lazy() {
        let mut e = Eval { budget: 64, bindings: vec![], lookup: |_: &str| panic!("unused dependency") };
        assert_eq!(e.run("0>1 ? missing : [1,2]"), Some(vec![(0, [1., 2.])]));
        assert_eq!(e.run("if(0==0){[1,2]}else{[1/0,missing]}"), Some(vec![(0, [1., 2.])]));
        assert!(e.run("0>1 ? [1,2] : [1/0,1]").is_none());
    }
    #[test]
    fn bounded_scale_conditionals_use_both_dimensions() {
        let mut e = Eval { budget: 64, bindings: vec![("value".into(), pair([100., 100.]))], lookup: |_: &str| None };
        assert_eq!(e.run("w=200; n=Math.min(100,10000/w); if (n<100) {[n,n];} else {value;}"), Some(vec![(0, [50., 50.])]));
        assert_eq!(e.run("n>=100 ? value : [25,40]"), Some(vec![(0, [25., 40.])]));
    }
    #[test]
    fn paragraph_and_point_rectangles_use_distinct_extents() {
        let measured = || Some([-10., -30., 60., 32.]);
        let paragraph = Some([0., 0., 200., 80.]);
        assert_eq!(text_rect(&["time", "true"], paragraph, measured), paragraph);
        assert_eq!(text_rect(&["time", "false"], paragraph, measured), measured());
        assert_eq!(text_rect(&[""], None, measured), measured());
        assert_eq!(text_rect(&["0", "true"], None, measured), measured());
        assert!(text_rect(&[""], None, || None).is_none());
        assert!(text_rect(&["time+1"], None, measured).is_none());
        assert!(text_rect(&[""], None, || Some([0., 0., f64::NAN, 15.])).is_none());
    }
    #[test]
    fn vector_width_ratio_and_position_keep_layer_units() {
        let mut e = Eval {
            budget: 64,
            bindings: vec![("value".into(), pair([100., 50.]))],
            lookup: |s: &str| match s {
                "sourceRectAtTime()" => Some(Value::Box([-8., -20., 80., 30.])),
                "thisComp.layer(1).sourceRectAtTime(time,false).width" => Some(scalar(160.)),
                _ => None,
            },
        };
        assert_eq!(
            e.run("r=sourceRectAtTime(); [thisComp.layer(1).sourceRectAtTime(time,false).width / r.width * 100, value[1]+r.top]"),
            Some(vec![(0, [200., 30.])])
        );
    }
    #[test]
    fn vectors_keep_keys_and_components() {
        let mut e = Eval {
            budget: 64,
            bindings: vec![("value".into(), pair([3., 7.]))],
            lookup: |s: &str| (s == "thisComp.layer(2).position").then(|| Value::Pair([vec![(0, 5.), (30, 35.)], vec![(0, 8.)]])),
        };
        let expr = "var pos=thisComp.layer(2).position; [pos[0],pos[1]] * 2 + value";
        assert_eq!(e.run(expr), Some(vec![(0, [13., 23.]), (30, [73., 23.])]));
        assert!(e.run("value / 0").is_none());
        assert!(e.run("[value[2],8]").is_none());
    }
    #[test]
    fn metrics_resolve_only_unquoted_owner_queries() {
        let mut tags = std::collections::BTreeSet::new();
        let src = "R=thisComp.layer(2).sourceRectAtTime(time,false); [10/R.width,R.height] // thisLayer.sourceRectAtTime()";
        assert!(metric_tags(src, false, |_, pick| (pick == Some(Pick::Index(2))).then_some("other"), &mut tags).is_some());
        assert!(tags.contains("other") && tags.contains("scale_rect_division") && tags.contains("scale_rect_height"));
        tags.clear();
        assert!(metric_tags("effect('sourceRectAtTime().width')(1)", true, |_, _| Some("bad"), &mut tags).is_some());
        assert!(tags.is_empty());
    }
}
