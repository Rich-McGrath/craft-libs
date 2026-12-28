//! Bounded scalar controller references, never an expression interpreter.
//! Select only a unique typed parameter, never the first string match.
#[path = "alias.rs"]
mod alias;
#[path = "numeric.rs"]
mod numeric;
#[path = "vector_expr.rs"]
pub(super) mod vector_expr;
use super::{
    curves, formula,
    literal::{Inspection, Remap, decimal},
};
use craft_aep::{CompHeader, Layer, ParamValue, Project, PropNode};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Pick<'a> {
    Name(&'a str),
    Index(usize),
}
impl Pick<'_> {
    fn matches(self, index: usize, name: Option<&str>) -> bool {
        match self {
            Self::Name(s) => Some(s) == name,
            Self::Index(n) => n == index,
        }
    }
}
fn argument(s: &str) -> Option<(Pick<'_>, &str)> {
    let s = s.trim_ascii_start().strip_prefix('(')?.trim_ascii_start();
    let (pick, tail) = if let Some(q @ ('"' | '\'')) = s.chars().next() {
        let (v, tail) = s[1..].split_once(q)?;
        if v.is_empty() || v.len() > 256 || v.contains('\\') || v.chars().any(char::is_control) {
            return None;
        }
        (Pick::Name(v), tail)
    } else {
        let n = s.as_bytes().iter().take_while(|c| c.is_ascii_digit()).count();
        if n == 0 || n > 3 || s.starts_with('0') {
            return None;
        }
        (Pick::Index(s[..n].parse().ok()?), &s[n..])
    };
    Some((pick, tail.trim_ascii_start().strip_prefix(')')?.trim_ascii_start()))
}

pub(super) struct Reference<'a> {
    composition: Option<&'a str>,
    layer: Option<Pick<'a>>,
    effect: Pick<'a>,
    param: Pick<'a>,
}
pub(super) fn expand_aliases(s: &str) -> Option<String> {
    alias::expand(s)
}
pub(super) fn constant_scalar(s: &str) -> Option<f64> {
    let keys = numeric::project(s, (1, 1, 1), &mut None, None, &[], |_| None)?;
    let x = keys.first()?.1;
    keys.iter().all(|v| v.1 == x).then_some(x)
}
pub(super) fn constant_pair(s: &str) -> Option<[f64; 2]> {
    let keys = numeric::pair(s, (1, 1, 1), [100., 100.], |_| None)?;
    let xy = keys.first()?.1;
    keys.iter().all(|v| v.1 == xy).then_some(xy)
}
pub(super) fn reference(s: &str) -> Option<(Reference<'_>, &str)> {
    let s = s.trim_ascii();
    let (composition, layer, tail) = if s.starts_with("comp(") {
        let (Pick::Name(name), rest) = argument(&s[4..])? else { return None };
        let (layer, tail) = argument(rest.strip_prefix(".layer")?)?;
        (Some(name), Some(layer), tail.strip_prefix('.')?)
    } else if let Some(tail) = s.strip_prefix("thisComp.layer") {
        let (layer, tail) = argument(tail)?;
        (None, Some(layer), tail.strip_prefix('.')?)
    } else {
        (None, None, s.strip_prefix("thisLayer.").unwrap_or(s))
    };
    let (effect, tail) = argument(tail.strip_prefix("effect")?)?;
    let (param, tail) = argument(tail)?;
    Some((Reference { composition, layer, effect, param }, tail.strip_prefix(".value").unwrap_or(tail).trim_ascii()))
}

fn path_reference(s: &str) -> Option<[Pick<'_>; 3]> {
    let (layer, tail) = argument(s.strip_prefix("thisComp.").unwrap_or(s).strip_prefix("layer")?)?;
    let (group, tail) = argument(tail.strip_prefix(".content")?)?;
    let (item, tail) = argument(tail.strip_prefix(".content")?)?;
    matches!(tail, ".path" | ".path.value").then_some([layer, group, item])
}

#[test]
fn path_reference_needs_a_complete_selector() {
    assert_eq!(
        path_reference("thisComp.layer('L').content(1).content('Path 1').path"),
        Some([Pick::Name("L"), Pick::Index(1), Pick::Name("Path 1")])
    );
    assert_eq!(path_reference("layer(2).content(1).content(3).path.value"), Some([Pick::Index(2), Pick::Index(1), Pick::Index(3)]));
    for s in [
        "layer(1).content(1).content(1).path + 1",
        "layer(1).content(1).content(1).path.valueAtTime(0)",
        "layer(1).content(1).content(1).position",
        "layer(index).content(1).content(2).path",
    ] {
        assert!(path_reference(s).is_none());
    }
}

pub(super) fn linked_path<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    expr: &str,
) -> Result<(craft_aep::PropGroup<'f, 'a>, i32), &'static str> {
    let body = clean_color_expression(expr).ok_or("gradient_link_alias")?;
    let [which, group, item] = path_reference(&body).ok_or("gradient_link_syntax")?;
    let (src, _) = owner(p, layer, h, None, Some(which)).ok_or("gradient_link_owner")?;
    let info = src.header().ok_or("gradient_link_header")?;
    if info.layer_type != craft_aep::LayerType::Shape || info.stretch_den == 0 || u32::try_from(info.stretch).ok() != Some(info.stretch_den) {
        return Err("gradient_link_clock");
    }
    let delay = super::graph::timing::ticks(info.start, h.time_base.timescale).map_err(|_| "gradient_link_clock")?;
    let mut node = src.properties().ok_or("gradient_link_properties")?;
    for (pick, key, kind, err) in [
        (group, "ADBE Root Vectors Group", "ADBE Vector Group", "gradient_link_group"),
        (item, "ADBE Vectors Group", "ADBE Vector Shape - Group", "gradient_link_item"),
    ] {
        let Some(PropNode::Group(contents)) = node.get(key) else {
            return Err(err);
        };
        let entries = contents.entries();
        if entries.len() > 128 {
            return Err(err);
        }
        let mut selected = None;
        for (i, e) in entries.into_iter().enumerate() {
            let PropNode::Group(child) = e.node else {
                return Err(err);
            };
            if pick.matches(i + 1, child.user_name().as_deref()) && (e.match_name != kind || selected.replace(child).is_some()) {
                return Err(err);
            }
        }
        node = selected.ok_or(err)?;
    }
    Ok((node, delay))
}

type Track = Vec<(i32, f64)>;
fn exactly<T>(mut iter: impl Iterator<Item = T>) -> Option<T> {
    let v = iter.next()?;
    iter.next().is_none().then_some(v)
}

/// An unset layer name inherits the source's displayed name. Index
/// selectors still address the precise layer, including hidden layers.
fn selected_layer<'f, 'a>(p: &Project<'f, 'a>, c: &craft_aep::Comp<'f, 'a>, which: Pick<'_>) -> Result<Layer<'f, 'a>, &'static str> {
    if let Pick::Index(i) = which {
        return c.layers().nth(i.checked_sub(1).ok_or("color_layer_index")?).ok_or("color_layer_index");
    }
    let mut sources = std::collections::HashMap::new();
    for item in p.all_items() {
        if let Some(id) = item.id() {
            sources.entry(id).and_modify(|v| *v = None).or_insert(Some(item));
        }
    }
    let mut selected = None;
    for (i, l) in c.layers().enumerate() {
        let name = l.name().or_else(|| {
            let id = l.header()?.source_id?;
            sources.get(&id)?.as_ref()?.display_name()
        });
        if which.matches(i + 1, name.as_deref()) && selected.replace(l).is_some() {
            return Err("color_layer_ambiguous");
        }
    }
    selected.ok_or("color_layer_missing")
}
fn owner<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    composition: Option<&str>,
    pick: Option<Pick<'_>>,
) -> Option<(Layer<'f, 'a>, [u32; 2])> {
    if let Some(which) = pick {
        let comps = p.all_items().into_iter().filter_map(|i| i.comp());
        let c = exactly(comps.filter(|c| match composition {
            Some(n) => c.name().as_deref() == Some(n),
            None => c.layers().take(128).any(|l| l.chunk().as_chunk().zip(layer.chunk().as_chunk()).is_some_and(|(x, y)| std::ptr::eq(x, y))),
        }))?;
        if c.layers().take(129).count() > 128 {
            return None;
        }
        let src = c.header()?;
        if src.time_base.timescale != h.time_base.timescale || !formula::zero_clock(&src) {
            return None;
        }
        let target = selected_layer(p, &c, which).ok()?;
        Some((target, [src.width.into(), src.height.into()]))
    } else {
        Some((layer, [h.width.into(), h.height.into()]))
    }
}

fn field<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    r: Reference<'_>,
) -> Option<(Layer<'f, 'a>, craft_aep::EffectParam<'f, 'a>)> {
    let (owner, _) = owner(p, layer, h, r.composition, r.layer)?;
    let effects = owner.effects();
    if effects.len() > 128 {
        return None;
    }
    let fx = exactly(effects.iter().enumerate().filter_map(|(i, e)| r.effect.matches(i + 1, e.display_name().as_deref()).then_some(e)))?;
    let params = p.effect_params(fx);
    let field = exactly(params.iter().filter(|v| v.index != 0 && (r.param.matches(v.index, Some(&v.name)) || r.param == Pick::Name(&v.match_name))))?;
    if field.stored().is_some_and(|s| s.expression().is_some()) {
        return None;
    }
    Some((owner, field.clone()))
}
pub(super) fn linked_scalar<'f, 'a>(p: &Project<'f, 'a>, layer: Layer<'f, 'a>, h: &CompHeader, s: &str) -> Option<f64> {
    let body = clean_color_expression(s)?;
    ScalarPath::default().eval(p, layer, [h.width, h.height], &body, None).ok()
}
pub(super) fn effect_scalar<'f, 'a>(p: &Project<'f, 'a>, layer: Layer<'f, 'a>, h: &CompHeader, s: &str, base: Option<f64>) -> Option<f64> {
    let body = clean_color_expression(s)?;
    ScalarPath::default().eval(p, layer, [h.width, h.height], &body, base).ok()
}
pub(super) fn glow_scalar<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    x: &craft_aep::EffectParam<'_, '_>,
) -> Result<(f64, bool), &'static str> {
    let prop = x.stored().ok_or("glow_property")?;
    let body = prop.expression().and_then(|s| clean_color_expression(&s)).ok_or("glow_alias")?;
    let mut path = ScalarPath::default();
    if let Some(key) = property_key(prop) {
        path.active.push(key);
    }
    let size = [h.width, h.height];
    let base = scalar_base(x);
    if body.contains("scale") {
        let mut issue = "glow_scale_syntax";
        let mut operands = 0;
        let value = vector_expr::scalar_terms(&body, base, |s| {
            operands += 1;
            if operands > 8 {
                return None;
            }
            let result = match s {
                "thisComp.width" => Ok(f64::from(h.width)),
                "thisComp.height" => Ok(f64::from(h.height)),
                _ => {
                    if let Some((r, "")) = reference(s) {
                        path.field(p, layer, size, r)
                    } else {
                        vector_expr::scale_operand(p, layer, h, s)
                    }
                }
            };
            result.map_err(|tag| issue = tag).ok()
        });
        if let Some(v) = value {
            return Ok((v, path.self_read));
        }
        if issue != "glow_scale_syntax" {
            return Err(issue);
        }
    }
    let value = path.eval(p, layer, size, &body, base)?;
    Ok((value, path.self_read))
}
#[cfg(test)]
fn effect_number<'a>(body: &'a str, base: Option<f64>, size: [u16; 2], load: impl FnMut(Reference<'a>) -> Option<Track>) -> Option<f64> {
    evaluate_number(body, base, size, &mut None, load)
}
fn evaluate_number<'a>(
    body: &'a str,
    base: Option<f64>,
    [w, h]: [u16; 2],
    issue: &mut Option<&'static str>,
    mut load: impl FnMut(Reference<'a>) -> Option<Track>,
) -> Option<f64> {
    // The parser's numeric functions are pointwise. Two samples suffice
    // only after excluding every time source and nonconstant controller.
    if body
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|word| matches!(word, "time" | "timeToFrames" | "framesToTime" | "frameDuration"))
    {
        return None;
    }
    let constants = [("thisComp.width", f64::from(w)), ("thisComp.height", f64::from(h))];
    let values = numeric::project(body, (1, 1, 1), issue, base.map(|x| vec![(0, x)]), &constants, |r| {
        let track = load(r)?;
        let first = track.first()?.1;
        track.iter().all(|(_, v)| *v == first).then_some(track)
    })?;
    let first = values.first()?.1;
    values.iter().all(|(_, v)| *v == first).then_some(first)
}

#[test]
fn effect_geometry_uses_owner_dimensions_and_local_value_only() {
    let eval = |body, base| effect_number(body, base, [1280, 720], |_| Some(vec![(0, 2.)]));
    assert_eq!(eval("value * thisComp.width / 640", Some(5.)), Some(10.));
    assert_eq!(eval("thisComp.height / 72 * effect(1)(1)", None), Some(20.));
    assert_eq!(eval("value * 3", None), None);
    assert_eq!(eval("time * (1-time)", None), None);
    assert_eq!(eval("framesToTime(3)", None), None);
    assert_eq!(effect_number("effect(1)(1)", None, [100, 100], |_| Some(vec![(0, 2.), (20, 6.)])), None);
}

pub(super) fn clean_color_expression(mut src: &str) -> Option<String> {
    if src.len() > 4096 {
        return None;
    }
    let mut out = String::new();
    while !src.is_empty() {
        if src.starts_with("//") {
            src = &src[src.find(['\r', '\n']).unwrap_or(src.len())..];
            out.push(' ');
        } else if src.starts_with("/*") {
            src = &src[src[2..].find("*/")? + 4..];
            out.push(' ');
        } else {
            let ch = src.chars().next()?;
            src = &src[ch.len_utf8()..];
            out.push(ch);
            if matches!(ch, '\'' | '"') {
                let end = src.find(ch)?;
                let name = &src[..end];
                if name.contains('\\') {
                    return None;
                }
                out.push_str(name);
                out.push(ch);
                src = &src[end + 1..];
            }
        }
    }
    let body = alias::expand(&out)?;
    let body = body.trim_ascii().trim_end_matches(';').trim_ascii_end();
    let mut expression = body;
    if let Some((declaration, tail)) = body.rsplit_once([';', '\r', '\n'])
        && let Some((lhs, rhs)) = declaration.split_once('=')
    {
        let id = lhs.trim_ascii();
        let id = ["var ", "let ", "const "].into_iter().find_map(|kw| id.strip_prefix(kw)).unwrap_or(id).trim_ascii();
        if !id.is_empty()
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && !id.as_bytes()[0].is_ascii_digit()
            && tail.trim_ascii().strip_prefix(id).is_some_and(|s| matches!(s, "" | ".value"))
        {
            expression = rhs.trim_ascii();
        }
    }
    Some(expression.to_owned())
}

pub(super) type ColorField<'f, 'a> = (Layer<'f, 'a>, craft_aep::EffectParam<'f, 'a>, usize);
// Identity never outlives the current evaluation. The header bytes belong
// to the exact property in either an indexed or an owned project.
fn property_key(prop: craft_aep::Property<'_, '_>) -> Option<usize> {
    let bytes = prop.header()?;
    (!bytes.is_empty()).then_some(bytes.as_ptr() as usize)
}
fn scalar_base(v: &craft_aep::EffectParam<'_, '_>) -> Option<f64> {
    match v.recorded_value()? {
        ParamValue::Number(n) if n.is_finite() => Some(n),
        ParamValue::Bool(b) => Some(f64::from(u8::from(b))),
        _ => None,
    }
}

#[derive(Default)]
struct ScalarPath {
    active: Vec<usize>,
    reads: u8,
    formulas: u8,
    self_read: bool,
}
impl ScalarPath {
    fn follow(&mut self, key: usize, base: Option<f64>, visit: impl FnOnce(&mut Self) -> Result<f64, &'static str>) -> Result<f64, &'static str> {
        // Direct access to the property itself reads the pre-expression input.
        // Never substitute that value for cycles through other properties.
        if self.active.last() == Some(&key) {
            self.self_read = true;
            return base.ok_or("glow_self_missing_base");
        }
        if self.active.contains(&key) {
            return Err("glow_chain_cycle");
        }
        if self.active.len() >= 16 {
            return Err("glow_chain_limit");
        }
        self.active.push(key);
        let value = visit(self);
        self.active.pop();
        value
    }
    fn eval<'f, 'a>(
        &mut self,
        p: &Project<'f, 'a>,
        layer: Layer<'f, 'a>,
        size: [u16; 2],
        body: &str,
        base: Option<f64>,
    ) -> Result<f64, &'static str> {
        // Avoid a recursive formula parser for simple links and multipliers.
        let simple = reference(body).is_some_and(|(_, tail)| {
            tail.is_empty()
                || tail.split_at_checked(1).is_some_and(|(op, n)| matches!(op, "+" | "-" | "*" | "/") && decimal(n.trim_ascii().as_bytes()).is_some())
        });
        if !simple && self.formulas >= 4 {
            return Err("glow_formula_depth");
        }
        self.formulas += u8::from(!simple);
        let mut issue = "glow_numeric";
        let lookup = |r: Reference<'_>| match self.field(p, layer, size, r) {
            Ok(n) => Some(vec![(0, n)]),
            Err(tag) => {
                issue = tag;
                None
            }
        };
        let mut parse = None;
        let result =
            if simple { scalar(body, lookup).and_then(|v| v.first().map(|k| k.1)) } else { evaluate_number(body, base, size, &mut parse, lookup) };
        self.formulas -= u8::from(!simple);
        if issue == "glow_numeric" {
            issue = if body.contains("scale") {
                "glow_scale_operand"
            } else if body.contains("position") {
                "glow_position_operand"
            } else if body.contains("sourceRectAtTime") {
                "glow_bounds_operand"
            } else if body.contains("transform") {
                "glow_transform_operand"
            } else if body.contains("width") || body.contains("height") {
                "glow_extent_operand"
            } else if body.contains("content(") {
                "glow_shape_operand"
            } else if body.contains("value") && base.is_none() {
                "glow_missing_base"
            } else {
                parse.unwrap_or("glow_numeric")
            };
        }
        result.ok_or(issue)
    }
    fn field<'f, 'a>(&mut self, p: &Project<'f, 'a>, layer: Layer<'f, 'a>, size: [u16; 2], r: Reference<'_>) -> Result<f64, &'static str> {
        if self.reads >= 32 {
            return Err("glow_read_limit");
        }
        self.reads += 1;
        let ((owner, v, _), canvas) = static_target(p, layer, r)?;
        if v.is_animated() {
            return Err("glow_controller_keys");
        }
        if !matches!(
            v.kind,
            craft_aep::ParamKind::FloatSlider
                | craft_aep::ParamKind::FixedSlider
                | craft_aep::ParamKind::IntSlider
                | craft_aep::ParamKind::Checkbox
                | craft_aep::ParamKind::Angle
        ) {
            return Err("glow_controller_type");
        }
        if let Some(prop) = v.stored().filter(|p| p.expression_enabled() == Some(true)) {
            let key = property_key(prop).ok_or("glow_property")?;
            let base = scalar_base(&v);
            return self.follow(key, base, |path| {
                let body = prop.expression().and_then(|s| clean_color_expression(&s)).ok_or("glow_chain_alias")?;
                path.eval(p, owner, canvas.unwrap_or(size), &body, base)
            });
        }
        match v.value() {
            Some(ParamValue::Number(n)) if n.abs() <= 100_000. => Ok(n),
            Some(ParamValue::Bool(b)) => Ok(f64::from(u8::from(b))),
            _ => Err("glow_static_target"),
        }
    }
}
#[test]
fn scalar_links_distinguish_self_cycles_siblings_and_depth() {
    let mut path = ScalarPath::default();
    path.active.push(10);
    assert_eq!(path.follow(10, Some(7.), |_| Err("unexpected")), Ok(7.));
    assert_eq!(path.follow(10, None, |_| Ok(5.)), Err("glow_self_missing_base"));
    assert_eq!(path.follow(20, None, |p| p.follow(10, Some(7.), |_| Ok(7.))), Err("glow_chain_cycle"));
    assert_eq!(path.follow(20, None, |_| Ok(2.)), Ok(2.));
    assert_eq!(path.active, [10]);
    path.active.extend(11..25);
    assert_eq!(path.follow(25, None, |_| Ok(5.)), Ok(5.));
    assert_eq!(path.follow(25, None, |p| p.follow(26, None, |_| Ok(5.))), Err("glow_chain_limit"));
}
#[test]
fn scalar_dimensions_are_local_to_each_link() {
    let output = effect_number("effect(1)(1) * thisComp.width", None, [800, 400], |_| {
        let v = effect_number("value / thisComp.width", Some(20.), [1600, 900], |_| None)?;
        Some(vec![(0, v)])
    });
    assert_eq!(output, Some(10.));
}
pub(super) fn static_field<'f, 'a>(p: &Project<'f, 'a>, layer: Layer<'f, 'a>, r: Reference<'_>) -> Result<ColorField<'f, 'a>, &'static str> {
    static_target(p, layer, r).map(|(field, _)| field)
}
type StaticTarget<'f, 'a> = (ColorField<'f, 'a>, Option<[u16; 2]>);
fn static_target<'f, 'a>(p: &Project<'f, 'a>, layer: Layer<'f, 'a>, r: Reference<'_>) -> Result<StaticTarget<'f, 'a>, &'static str> {
    let (source, canvas) = if let Some(which) = r.layer {
        let mut comps = p.all_items().into_iter().filter_map(|i| i.comp()).filter(|c| match r.composition {
            Some(n) => c.name().as_deref() == Some(n),
            None => c.layers().take(128).any(|l| l.chunk().as_chunk().zip(layer.chunk().as_chunk()).is_some_and(|(a, b)| std::ptr::eq(a, b))),
        });
        let c = comps.next().ok_or("color_comp_missing")?;
        if comps.next().is_some() || c.layers().take(129).count() > 128 {
            return Err("color_comp_ambiguous");
        }
        let h = c.header().ok_or("color_comp_header")?;
        (selected_layer(p, &c, which)?, Some([h.width, h.height]))
    } else {
        (layer, None)
    };
    let fx = source.effects();
    if fx.len() > 128 {
        return Err("color_limit");
    }
    let (index, e) = exactly(
        fx.iter().enumerate().filter(|(i, e)| r.effect.matches(i + 1, e.display_name().as_deref()) || r.effect == Pick::Name(e.match_name())),
    )
    .ok_or("color_effect_reference")?;
    let field = exactly(
        p.effect_params(e).into_iter().filter(|v| v.index != 0 && (r.param.matches(v.index, Some(&v.name)) || r.param == Pick::Name(&v.match_name))),
    )
    .ok_or("color_param_reference")?;
    Ok(((source, field, index), canvas))
}
fn color_field<'f, 'a>(p: &Project<'f, 'a>, layer: Layer<'f, 'a>, r: Reference<'_>) -> Result<ColorField<'f, 'a>, &'static str> {
    let (source, field, index) = static_field(p, layer, r)?;
    if field.kind != craft_aep::ParamKind::Color {
        return Err("color_param_type");
    }
    Ok((source, field, index))
}
pub(super) fn linked_color<'f, 'a>(p: &Project<'f, 'a>, mut layer: Layer<'f, 'a>, s: &str) -> Result<ColorField<'f, 'a>, &'static str> {
    let mut body = clean_color_expression(s).ok_or("color_alias")?;
    for _ in 0..4 {
        let (r, tail) = reference(&body).ok_or_else(|| {
            if body.contains("if(") || body.contains("if ") || body.contains('?') {
                "color_conditional"
            } else if body.contains('[') {
                "color_vector"
            } else if body.contains("effect(") {
                "color_path"
            } else if body.contains("content(") {
                "color_shape"
            } else {
                "color_syntax"
            }
        })?;
        if !tail.is_empty() {
            return Err("color_modifier");
        }
        let result = color_field(p, layer, r)?;
        let (_, field, _) = &result;
        if field.is_animated() {
            return Err("color_keyed");
        }
        let Some(prop) = field.stored().filter(|prop| prop.expression_enabled() == Some(true)) else {
            return Ok(result);
        };
        layer = result.0;
        let expr = prop.expression().ok_or("color_chain")?;
        body = clean_color_expression(&expr).ok_or("color_chain")?;
    }
    Err("color_depth")
}

#[test]
fn color_alias_and_direct_assignments_are_bounded() {
    let s = clean_color_expression("var who=thisComp.layer(2); var source = who.effect(1)(1); source.value; // OK");
    assert_eq!(s.as_deref(), Some("thisComp.layer(2).effect(1)(1)"));
    let s = clean_color_expression("effect(\"x // white\")(1);");
    assert_eq!(s.as_deref(), Some("effect(\"x // white\")(1)"));
    assert!(clean_color_expression("/* broken").is_none());
}
fn read<'f, 'a>(p: &Project<'f, 'a>, layer: Layer<'f, 'a>, h: &CompHeader, r: Reference<'_>) -> Option<Track> {
    let clock = h.time_base.timescale;
    let (owner, field) = field(p, layer, h, r)?;
    if !matches!(field.kind, craft_aep::ParamKind::FloatSlider | craft_aep::ParamKind::Checkbox | craft_aep::ParamKind::Angle) {
        return None;
    }
    if !field.is_animated() {
        let value = match field.value()? {
            ParamValue::Number(n) => n,
            ParamValue::Bool(v) => f64::from(u8::from(v)),
            _ => return None,
        };
        return (value.abs() <= 100_000.).then_some(vec![(0, value)]);
    }
    let prop = field.stored()?;
    let header = owner.header()?;
    if prop.dims() != Some(1)
        || prop.time_scale() != Some(clock)
        || clock == 0
        || header.start.num != 0
        || header.stretch_den == 0
        || u32::try_from(header.stretch).ok() != Some(header.stretch_den)
    {
        return None;
    }
    curves::keys(prop, |v| v.first().copied())
}

fn scalar(s: &str, load: impl FnOnce(Reference<'_>) -> Option<Track>) -> Option<Track> {
    let (r, tail) = reference(s)?;
    let mut keys = load(r)?;
    if keys.is_empty() || keys.len() > 512 {
        return None;
    }
    if !tail.is_empty() {
        let (op, number) = tail.split_at_checked(1)?;
        let x = decimal(number.trim_ascii().as_bytes())?;
        for (_, v) in &mut keys {
            *v = match op {
                "+" => *v + x,
                "-" if !tail.starts_with("--") => *v - x,
                "*" => *v * x,
                "/" if x != 0. => *v / x,
                _ => return None,
            };
        }
    }
    keys.iter().all(|(_, v)| v.abs() <= 100_000.).then_some(keys)
}

// Geometry2 uses percent even for stored values below one.
pub(super) fn transform_percent<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    prop: craft_aep::Property<'f, 'a>,
    delay: i32,
    l: &super::Layer,
    tags: &mut Vec<&'static str>,
) -> Option<Track> {
    let mut base = if prop.is_animated() {
        opacity_samples(prop, h.time_base.timescale, delay, tags)
    } else {
        prop.static_value().and_then(|v| v.first().map(|x| vec![(0, *x)]))
    };
    if prop.expression_enabled() != Some(true) {
        return base;
    }
    let body = clean_color_expression(&prop.expression()?)?;
    if let Some(v) = linked_scalar(p, layer, h, &body) {
        return Some(vec![(0, v)]);
    }
    if let Some(mut keys) = vector_opacity(p, layer, h, prop, tags) {
        for k in &mut keys {
            k.1 *= 100.;
        }
        return Some(keys);
    }
    for (part, tag) in [
        ("scale", "shape_formula_scale"),
        ("effect(", "shape_formula_controller"),
        ("value", "shape_formula_base"),
        ("time", "shape_formula_time"),
        ("index", "shape_formula_index"),
        ("layer(", "shape_formula_layer"),
        ("sourceRectAtTime", "shape_formula_bounds"),
        ("key(", "shape_formula_key"),
    ] {
        if body.contains(part) {
            tags.push(tag);
        }
    }
    let mut expr = alias::expand(&body)?;
    if expr.contains("thisLayer.transform.opacity") {
        if expr.contains("value") {
            return None;
        }
        expr = expr.replace("thisLayer.transform.opacity", "value");
        base = Some(if l.opacities.is_empty() { vec![(0, l.opacity)] } else { l.opacities.clone() });
    }
    let mut issue = None;
    let mut reads = 0;
    let result = numeric::project(
        &expr,
        (h.time_base.timescale, h.time_base.frame_duration, i32::try_from(h.duration_units).ok()?),
        &mut issue,
        base,
        &[],
        |r| {
            reads += 1;
            if reads > 8 {
                return None;
            }
            read(p, layer, h, r)
        },
    );
    if let Some(tag) = issue {
        tags.push(tag);
    }
    result
}
fn opacity_samples(prop: craft_aep::Property<'_, '_>, clock: u32, delay: i32, diag: &mut Vec<&'static str>) -> Option<Track> {
    let rate = prop.time_scale()?;
    if rate == 0 || clock == 0 {
        return None;
    }
    let mut keys = if let Some(keys) = curves::keys(prop, |v| v.first().copied()) {
        keys
    } else {
        let list = prop.keys()?;
        if list.is_empty() || list.len() > 512 {
            return None;
        }
        let mut points = Vec::new();
        let mut hold = None;
        for key in list.keyframes() {
            let time = key.time_units()?;
            if let Some((t, x)) = hold
                && time.checked_sub(t)? > 1
            {
                points.push((time - 1, x));
            }
            let x = *key.value()?.first()?;
            points.push((time, x));
            hold = (key.interpolation_out()? == craft_aep::Interpolation::Hold).then_some((time, x));
        }
        if points.len() > 512 || points.len() < list.len() {
            return None;
        }
        if !diag.contains(&"group_linearized") {
            diag.push("group_linearized");
        }
        points
    };
    for k in &mut keys {
        k.0 = i32::try_from(i64::from(k.0) * i64::from(clock) / i64::from(rate)).ok()?.checked_add(delay)?;
    }
    (!keys.is_empty() && keys.windows(2).all(|w| w[0].0 < w[1].0)).then_some(keys)
}

fn opacity_units(keys: &mut [(i32, f64)]) -> Option<()> {
    if !keys.iter().all(|k| k.1.is_finite() && (-100.0..=100.).contains(&k.1)) {
        return None;
    }
    // Accept percent storage when a full-scale endpoint disambiguates the range.
    let percent = keys.iter().any(|k| k.1 == 100.);
    if !percent && keys.iter().any(|k| k.1.abs() > 1.1) {
        return None;
    }
    for k in keys {
        k.1 = (if percent { k.1 / 100. } else { k.1 }).clamp(0., 1.);
    }
    Some(())
}

// A bounded, direct transform opacity link can follow a layer on a shared
// clock. Do not recurse through chains or infer opacity from another field.
fn opacity_reference(body: &str) -> Option<(Option<&str>, Pick<'_>)> {
    let (comp, tail) = if let Some(rest) = body.strip_prefix("comp") {
        let (Pick::Name(name), tail) = argument(rest)? else {
            return None;
        };
        (Some(name), tail)
    } else {
        (None, body.strip_prefix("thisComp")?)
    };
    let (pick, tail) = argument(tail.strip_prefix(".layer")?)?;
    let tail = tail.strip_prefix('.')?;
    let field = tail.strip_prefix("transform.").unwrap_or(tail);
    matches!(field, "opacity" | "opacity.value").then_some((comp, pick))
}

pub(super) fn vector_opacity<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    prop: craft_aep::Property<'f, 'a>,
    tags: &mut Vec<&'static str>,
) -> Option<Track> {
    let body = clean_color_expression(&prop.expression()?)?;
    for (token, tag) in [
        ("opacity", "vector_opacity_link"),
        ("thisComp.", "vector_opacity_local"),
        ("+", "vector_opacity_add"),
        ("-", "vector_opacity_sub"),
        ("/", "vector_opacity_div"),
        ("=", "vector_opacity_assign"),
        (";", "vector_opacity_seq"),
        ("index", "vector_opacity_index"),
        ("source", "vector_opacity_source"),
        ("layer(", "vector_opacity_layer"),
        ("Opacity", "vector_opacity_named"),
        ("value", "vector_opacity_value"),
        ("active", "vector_opacity_active"),
        ("enabled", "vector_opacity_enabled"),
        ("parent", "vector_opacity_parent"),
        ("*", "vector_opacity_mul"),
        ("transform", "vector_opacity_transform"),
        ("?", "vector_opacity_ternary"),
        ("comp(", "vector_opacity_comp"),
    ] {
        if body.contains(token) {
            tags.push(tag);
        }
    }
    let (comp, pick, expr) = opacity_expression(&body)?;
    if expr != "value" {
        tags.push("vector_opacity_arithmetic");
    }
    tags.push("vector_opacity_direct");
    let (src, _) = owner(p, layer, h, comp, Some(pick))?;
    let info = src.header()?;
    if info.stretch_den == 0 || u32::try_from(info.stretch).ok() != Some(info.stretch_den) {
        return None;
    }
    let PropNode::Property(field) = src.properties()?.find(&["ADBE Transform Group", "ADBE Opacity"])? else { return None };
    if field.expression_enabled() == Some(true) {
        if comp.is_some() {
            return None;
        }
        tags.push("vector_opacity_dependency");
    }
    let delay = super::graph::timing::ticks(info.start, h.time_base.timescale).ok()?;
    let mut source = group_opacity(p, src, h, field, delay, tags)?;
    if expr == "value" {
        return Some(source);
    }
    for (_, v) in &mut source {
        *v *= 100.;
    }
    let mut values = numeric::project(
        &expr,
        (h.time_base.timescale, h.time_base.frame_duration, i32::try_from(h.duration_units).ok()?),
        &mut None,
        Some(source),
        &[],
        |_| None,
    )?;
    for (_, v) in &mut values {
        *v = (*v / 100.).clamp(0., 1.);
    }
    Some(values)
}

fn opacity_expression(body: &str) -> Option<(Option<&str>, Pick<'_>, String)> {
    if let Some((comp, pick)) = opacity_reference(body) {
        return Some((comp, pick, "value".into()));
    }
    // Only one complete layer reference is allowed as input. Reject
    // additional code and ambiguous selectors. Numeric evaluation
    // still validates all arithmetic surrounding the reference.
    let start = body.find("layer(")?;
    let (before, ref_body) = body.split_at(start);
    let before = before.strip_suffix("thisComp.").unwrap_or(before);
    if before.contains("value") || before.ends_with('.') || before.ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let (pick, tail) = argument(ref_body.strip_prefix("layer")?)?;
    let tail = tail.strip_prefix('.')?;
    let rest = tail.strip_prefix("transform.").unwrap_or(tail).strip_prefix("opacity")?;
    let rest = rest.strip_prefix(".value").unwrap_or(rest);
    if rest.contains("value") || rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '.') {
        return None;
    }
    let expr = format!("{before}value{rest}");
    if expr.contains(['\'', '"', '`']) {
        return None;
    }
    Some((None, pick, expr))
}

#[test]
fn opacity_layer_reference_never_selects_another_property() {
    assert_eq!(opacity_reference("thisComp.layer(2).transform.opacity"), Some((None, Pick::Index(2))));
    assert_eq!(opacity_reference("comp('A').layer('B').opacity.value"), Some((Some("A"), Pick::Name("B"))));
    assert_eq!(opacity_reference("thisComp.layer(2).transform.opacity*2"), None);
    assert_eq!(opacity_reference("thisComp.layer(2).effect(1)(1)"), None);
    assert_eq!(opacity_expression("100 - thisComp.layer(2).transform.opacity"), Some((None, Pick::Index(2), "100 - value".into())));
    assert_eq!(opacity_expression("layer(2).opacity/3"), Some((None, Pick::Index(2), "value/3".into())));
    assert!(opacity_expression("thisComp.layer(1).opacity+value").is_none());
    assert!(opacity_expression("fake.layer(1).opacity").is_none());
}

// Bind only local authored keys. Interpolated samples are deliberately not
// key ordinals. Never rewrite selector text, member keys, or comments.
fn shape_symbols(mut src: &str, times: &[f64], values: &[[f64; 2]], mut clock: impl FnMut(&str) -> Option<String>) -> Option<String> {
    if src.len() > 4096 || times.len() > 512 || !src.is_ascii() {
        return None;
    }
    let mut out = String::new();
    while !src.is_empty() {
        if out.len() > 4096 || src.starts_with("//") || src.starts_with("/*") {
            return None;
        }
        let first = src.as_bytes()[0];
        if matches!(first, b'"' | b'\'') {
            let i = src[1..].find(first as char)? + 2;
            if src[..i].contains('\\') {
                return None;
            }
            out.push_str(&src[..i]);
            src = &src[i..];
            continue;
        }
        let n = src.bytes().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'$')).count();
        if n == 0 {
            out.push(first as char);
            src = &src[1..];
            continue;
        }
        let (word, tail) = src.split_at(n);
        src = tail;
        if out.trim_ascii_end().ends_with('.') {
            out.push_str(word);
            continue;
        }
        match word {
            "numKeys" | "thisProperty.numKeys" => out.push_str(&times.len().to_string()),
            "key" | "thisProperty.key" => {
                let (k, tail) = src.trim_ascii_start().strip_prefix('(')?.split_once(')')?;
                let i = match k.trim_ascii() {
                    "numKeys" | "thisProperty.numKeys" => times.len(),
                    n => n.parse::<usize>().ok()?,
                }
                .checked_sub(1)?;
                let tail = tail.trim_ascii_start().strip_prefix('.')?;
                if let Some(rest) = tail.strip_prefix("time") {
                    out.push_str(&times.get(i)?.to_string());
                    src = rest;
                } else {
                    let rest = tail.strip_prefix("value")?;
                    let [x, y] = *values.get(i)?;
                    if let Some(r) = rest.strip_prefix("[0]") {
                        out.push_str(&x.to_string());
                        src = r;
                    } else if let Some(r) = rest.strip_prefix("[1]") {
                        out.push_str(&y.to_string());
                        src = r;
                    } else {
                        out.push_str(&format!("[{x},{y}]"));
                        src = rest;
                    }
                }
                if src.starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '$')) {
                    return None;
                }
            }
            "inPoint"
            | "outPoint"
            | "startTime"
            | "thisLayer.inPoint"
            | "thisLayer.outPoint"
            | "thisLayer.startTime"
            | "thisComp.duration"
            | "thisComp.frameDuration" => out.push_str(&clock(word)?),
            _ => out.push_str(word),
        }
    }
    (out.len() <= 4096).then_some(out)
}

fn transform_pair(v: &[f64], unit: f64) -> Option<[f64; 2]> {
    Some([*v.first()? * unit, *v.get(1)? * unit])
}

#[test]
fn local_transform_keys_bind_percent_scale_but_pixel_position() {
    let v = [0.75, 1.25, 1.];
    let bind = |unit| {
        let xy = transform_pair(&v, unit)?;
        shape_symbols("linear(time,inPoint,key(1).time,[0,0],key(1).value)", &[1.5], &[xy], |w| (w == "inPoint").then(|| "0.5".to_owned()))
    };
    assert_eq!(bind(100.).as_deref(), Some("linear(time,0.5,1.5,[0,0],[75,125])"));
    assert_eq!(bind(1.).as_deref(), Some("linear(time,0.5,1.5,[0,0],[0.75,1.25])"));
    assert!(transform_pair(&[1.], 100.).is_none());
}

fn shape_body(
    src: &str,
    prop: craft_aep::Property<'_, '_>,
    layer: Layer<'_, '_>,
    h: &CompHeader,
    delay: i32,
    vector_unit: Option<f64>,
) -> Option<String> {
    if !formula::zero_clock(h) || h.time_base.timescale == 0 {
        return None;
    }
    let mut times = Vec::new();
    let mut values = Vec::new();
    if prop.is_animated() && (src.contains("key") || src.contains("numKeys")) {
        let list = prop.keys()?;
        if list.len() > 512 || prop.time_scale() != Some(h.time_base.timescale) {
            return None;
        }
        for key in list.keyframes() {
            times.push(f64::from(key.time_units()?.checked_add(delay)?) / f64::from(h.time_base.timescale));
            if let Some(unit) = vector_unit {
                let v = key.value()?;
                let xy = transform_pair(&v, unit)?;
                if !xy.iter().all(|x| x.abs() <= 100000.) {
                    return None;
                }
                values.push(xy);
            }
        }
        if times.len() != list.len() || times.windows(2).any(|k| k[0] >= k[1]) {
            return None;
        }
    }
    let header = layer.header()?;
    shape_symbols(src, &times, &values, |word| formula::clock_symbols(word, &header, h))
}

/// Resolve an expression on a shape's size or local position. The supplied
/// pre-expression samples have already been shifted to composition time.
pub(super) fn shape_vector<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    prop: craft_aep::Property<'f, 'a>,
    base: [f64; 2],
    delay: i32,
    keys: &[(i32, [f64; 2])],
) -> Option<formula::Motion> {
    if prop.expression_enabled() != Some(true) || !matches!(prop.dims(), Some(2 | 3)) || keys.len() > 512 || prop.is_animated() == keys.is_empty() {
        return None;
    }
    let raw = prop.chunk().child(b"Utf8")?.bytes()?;
    if raw.len() > 4096 {
        return None;
    }
    let src = std::str::from_utf8(raw).ok()?.trim_ascii().trim_end_matches(';').trim_ascii_end();
    let expanded = alias::expand(src)?;
    let body = shape_body(&expanded, prop, layer, h, delay, Some(1.))?;
    let result = if !keys.is_empty() && body.contains("value") {
        vector_expr::resolve_motion(p, layer, h, &body, base, true, keys)?
    } else {
        let mut calls = 0;
        formula::position(&body, base, h)
            .or_else(|| {
                numeric::pair(&body, (h.time_base.timescale, h.time_base.frame_duration, i32::try_from(h.duration_units).ok()?), base, |r| {
                    calls += 1;
                    if calls > 8 {
                        return None;
                    }
                    read(p, layer, h, r)
                })
            })
            .or_else(|| vector_expr::resolve(p, layer, h, &body, base, true))?
    };
    (!result.is_empty() && result.len() <= 512 && result.iter().all(|(_, xy)| xy.iter().all(|v| v.abs() <= 100000.))).then_some(result)
}

#[test]
fn local_shape_keys_respect_authored_indices_and_quoted_names() {
    let bind = |s: &str| shape_symbols(s, &[0.25, 1.5], &[[10., 20.], [80., 90.]], |name| (name == "inPoint").then(|| "0.125".to_string()));
    assert_eq!(
        bind("linear(time,key(1).time,key(numKeys).time,key(1).value,key(2).value)").as_deref(),
        Some("linear(time,0.25,1.5,[10,20],[80,90])")
    );
    assert_eq!(bind("effect('inPoint') + inPoint + key(1).value[1]").as_deref(), Some("effect('inPoint') + 0.125 + 20"));
    assert_eq!(bind("other.key(1).time").as_deref(), Some("other.key(1).time"));
    for s in ["key(0).time", "key(3).time", "key(i).time", "key(1).time2", "key(1).speed"] {
        assert!(bind(s).is_none());
    }
}

pub(super) fn group_opacity<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    prop: craft_aep::Property<'f, 'a>,
    delay: i32,
    diagnostics: &mut Vec<&'static str>,
) -> Option<Vec<(i32, f64)>> {
    opacity_track(p, layer, h, prop, delay, diagnostics, opacity_units)
}

// AEP §3.9, fixtures 454–461: unlike transform opacity, the vector
// paint and group values are percentages even when no key reaches 100.
fn paint_units(keys: &mut [(i32, f64)]) -> Option<()> {
    for (_, v) in keys {
        *v = super::layers::vector_gradient::paint_percent(&[*v])?;
    }
    Some(())
}

pub(super) fn matte_paint_opacity<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    prop: craft_aep::Property<'f, 'a>,
    delay: i32,
    diagnostics: &mut Vec<&'static str>,
) -> Option<Track> {
    if prop.dims() != Some(1) {
        return None;
    }
    opacity_track(p, layer, h, prop, delay, diagnostics, paint_units)
}

fn opacity_track<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    prop: craft_aep::Property<'f, 'a>,
    delay: i32,
    diagnostics: &mut Vec<&'static str>,
    normalize: fn(&mut [(i32, f64)]) -> Option<()>,
) -> Option<Track> {
    let (clock, frame) = (h.time_base.timescale, h.time_base.frame_duration);
    let mut tag = |name| {
        if !diagnostics.contains(&name) {
            diagnostics.push(name);
        }
    };
    let mut base = if prop.is_animated() {
        tag("group_opacity_keys");
        opacity_samples(prop, clock, delay, diagnostics)
    } else {
        prop.static_value().and_then(|v| v.first().copied()).map(|x| vec![(0, x)])
    };
    if let Some(keys) = &mut base
        && normalize(keys).is_none()
    {
        base = None;
    }
    if prop.expression_enabled() != Some(true) {
        return base;
    }
    if !diagnostics.contains(&"group_opacity_formula") {
        diagnostics.push("group_opacity_formula");
    }
    let raw = prop.chunk().child(b"Utf8")?.bytes()?;
    if raw.len() > 4096 {
        return None;
    }
    let src = std::str::from_utf8(raw).ok()?.trim_ascii();
    for (s, tag) in [
        ("random(", "group_random"),
        ("wiggle(", "group_wiggle"),
        ("time", "group_clock"),
        ("key(", "group_key"),
        ("effect(", "group_controller"),
        ("layer(", "group_layer"),
        ("if", "group_condition"),
        ("index", "group_index"),
        ("sourceRectAtTime", "group_bounds"),
        ("linear(", "group_linear"),
        ("valueAtTime", "group_sample"),
    ] {
        if src.contains(s) && !diagnostics.contains(&tag) {
            diagnostics.push(tag);
        }
    }
    let expanded = alias::expand(src)?;
    let expr = shape_body(&expanded, prop, layer, h, delay, None).or_else(|| super::literal::key_symbols(&expanded, prop, layer, h))?;
    for k in base.iter_mut().flatten() {
        k.1 *= 100.;
    }
    let mut reads = 0;
    let mut issue = None;
    let result = numeric::project(&expr, (clock, frame, i32::try_from(h.duration_units).ok()?), &mut issue, base, &[], |r| {
        reads += 1;
        if reads > 8 {
            return None;
        }
        read(p, layer, h, r)
    });
    if let Some(tag) = issue
        && !diagnostics.contains(&tag)
    {
        diagnostics.push(tag);
    }
    let mut keys = result?;
    for k in &mut keys {
        k.1 = (k.1 / 100.).clamp(0., 1.);
    }
    Some(keys)
}

fn vector<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    name: &str,
    scan: &mut Inspection,
    scope: Scope,
) -> Option<formula::Motion> {
    let PropNode::Property(prop) = layer.properties()?.find(&["ADBE Transform Group", name])? else { return None };
    if prop.expression_enabled() != Some(true) {
        return None;
    }
    let tr = layer.transform(h.width.into(), h.height.into())?;
    let position = name == "ADBE Position";
    let base = if position { tr.position.value } else { tr.scale_percent.value };
    if let Some(keys) = vector_source(p, layer, h, prop, [base[0], base[1]], position) {
        return Some(keys);
    }
    // Mattes have their own viewport, anchor and key clock. Their resolver
    // evaluates shape groups after establishing these local coordinates.
    // Unparented leaf expressions can depend on text metrics unavailable
    // until layout. Do not bake their stored geometry into a parent track.
    if matches!(scope, Scope::Matte) || (matches!(scope, Scope::Layer) && layer.header()?.parent_id.is_none()) {
        return None;
    }
    // A failed direct lookup can still be a valid chain of layer references.
    // Resolve before flattening so a child's projected bit cannot conceal a
    // different, unresolved transform higher in the hierarchy.
    match vector_expr::transform_chain(p, layer, h, !position) {
        Ok(keys) => {
            scan.fx_channels.insert(if position { "position_chain_projected" } else { "scale_chain_projected" });
            Some(keys)
        }
        Err(category) => {
            scan.fx_channels.insert(if position { "position_chain_unresolved" } else { "scale_chain_unresolved" });
            scan.fx_channels.insert(category);
            None
        }
    }
}
/// A point controller uses source pixels and is never a percentage scale.
pub(super) fn vector_source<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    prop: craft_aep::Property<'f, 'a>,
    base: [f64; 2],
    position: bool,
) -> Option<formula::Motion> {
    if !formula::zero_clock(h) {
        return None;
    }
    if prop.expression_enabled() != Some(true) || !matches!(prop.dims(), Some(2 | 3)) || prop.is_animated() {
        return None;
    }
    let raw = prop.chunk().child(b"Utf8")?.bytes()?;
    let source = std::str::from_utf8(raw).ok()?.trim_ascii().trim_end_matches(';').trim_ascii_end();
    let body = alias::expand(source)?;
    let mut v = if let Some((r, "")) = reference(&body) {
        let (owner, field) = field(p, layer, h, r)?;
        if !position || field.kind != craft_aep::ParamKind::Point {
            return None;
        }
        let (w, height) = p.layer_source_size(&owner)?;
        if w == 0 || height == 0 {
            return None;
        }
        if field.is_animated() {
            let src = field.stored()?;
            let info = owner.header()?;
            if src.time_scale() != Some(h.time_base.timescale)
                || info.start.num != 0
                || info.stretch_den == 0
                || u32::try_from(info.stretch).ok() != Some(info.stretch_den)
            {
                return None;
            }
            curves::keys(src, |xy| Some([*xy.first()? * f64::from(w), *xy.get(1)? * f64::from(height)]))?
        } else {
            vec![(0, field.point_px(w.into(), height.into())?)]
        }
    } else {
        let mut count = 0;
        numeric::pair(&body, (h.time_base.timescale, h.time_base.frame_duration, i32::try_from(h.duration_units).ok()?), base, |r| {
            count += 1;
            if count > 8 {
                return None;
            }
            read(p, layer, h, r)
        })
        .or_else(|| vector_expr::resolve(p, layer, h, &body, base, position))?
    };
    if v.is_empty() || v.iter().any(|(_, xy)| xy.iter().any(|a| !a.is_finite() || a.abs() > if position { 100000. } else { 1000. })) {
        return None;
    }
    if v.iter().all(|k| k.1 == v[0].1) {
        v.truncate(1);
    }
    Some(v)
}

#[derive(Clone, Copy)]
pub(super) enum Scope {
    Layer,
    Parent,
    Matte,
}

fn clocked_scalar<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    expr: &str,
    base: Option<Track>,
    issue: &mut Option<&'static str>,
) -> Option<Track> {
    let (clock, frame) = (h.time_base.timescale, h.time_base.frame_duration);
    let end = i32::try_from(h.duration_units).ok()?;
    let mut count = 0;
    let info = layer.header()?;
    let sec = |v: craft_aep::Rational| (v.den > 0).then(|| v.num as f64 / v.den as f64);
    let (a, b, start) = (sec(info.in_point()?)?, sec(info.out_point()?)?, sec(info.start)?);
    let symbols = [
        ("inPoint", a),
        ("outPoint", b),
        ("startTime", start),
        ("thisLayer.inPoint", a),
        ("thisLayer.outPoint", b),
        ("thisLayer.startTime", start),
        ("thisComp.duration", f64::from(end) / f64::from(clock)),
        ("thisComp.frameDuration", f64::from(frame) / f64::from(clock)),
    ];

    numeric::project(expr, (clock, frame, end), issue, base, &symbols, |r| {
        count += 1;
        if count > 8 {
            return None;
        }
        read(p, layer, h, r)
    })
}
/// A selector property evaluates on composition time. Its base keys are
/// already shifted to that clock. Never apply the layer offset twice.
pub(super) fn character_scalar<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    prop: craft_aep::Property<'f, 'a>,
    base: Option<Track>,
) -> Option<Track> {
    if !formula::zero_clock(h) || prop.dims() != Some(1) {
        return None;
    }
    let raw = prop.chunk().child(b"Utf8")?.bytes()?;
    if raw.len() > 4096 {
        return None;
    }
    let expr = alias::expand(std::str::from_utf8(raw).ok()?.trim_ascii())?;
    let keys = clocked_scalar(p, layer, h, &expr, base, &mut None)?;
    keys.iter().all(|(_, x)| x.abs() <= 65535.).then_some(keys)
}
pub(super) fn apply<'f, 'a>(p: &Project<'f, 'a>, layer: Layer<'f, 'a>, h: &CompHeader, scan: &mut Inspection, scope: Scope) {
    let spatial_only = matches!(scope, Scope::Parent);
    if !formula::zero_clock(h) || !(scan.skipped_parent_expression || scan.skipped_animation) {
        return;
    }
    for position in [true, false] {
        let _ = vector_expr::diagnostics(p, layer, h, position, scan);
    }
    if scan.position.is_empty()
        && let Some(track) = vector(p, layer, h, "ADBE Position", scan, scope)
    {
        scan.position = track;
        scan.projected |= 8;
    }
    if scan.scale.is_empty()
        && let Some(track) = vector(p, layer, h, "ADBE Scale", scan, scope)
    {
        scan.scale = track;
        scan.projected |= 16;
        if !spatial_only {
            scan.width_response = vector_expr::width_response(layer, h);
            if scan.width_response.is_some() {
                scan.fx_channels.insert("scale_width_response");
            }
        }
    }
    let Some(group) = layer.properties() else { return };
    let visibility = if spatial_only { None } else { visibility_switch(p, layer, h) };
    let mut key_failure = false;
    let mut issue = None;
    let mut load = |name: &str| -> Option<Track> {
        let PropNode::Property(prop) = (if name == "ADBE Time Remapping" { group.get(name) } else { group.find(&["ADBE Transform Group", name]) })?
        else {
            return None;
        };
        if prop.expression_enabled() != Some(true) || prop.dims() != Some(1) || (prop.is_animated() && name != "ADBE Time Remapping") {
            return None;
        }
        let raw = prop.chunk().child(b"Utf8")?.bytes()?;
        let body = std::str::from_utf8(raw).ok()?.trim_ascii();
        if body.len() > 4096 {
            return None;
        }
        let expanded;
        let body = if name != "ADBE Time Remapping" {
            expanded = alias::expand(body)?;
            expanded.as_str()
        } else {
            body
        };
        if let Some(v) = formula::body(body.as_bytes()).and_then(|expr| scalar(expr, |r| read(p, layer, h, r))) {
            return Some(v);
        }
        let clock = h.time_base.timescale;
        let remap = name == "ADBE Time Remapping";
        let base = if remap && prop.is_animated() {
            if prop.time_scale() == Some(clock) {
                curves::keys(prop, |v| v.first().copied()).and_then(|mut keys| {
                    let offset = super::graph::timing::ticks(layer.header()?.start, clock).ok()?;
                    for key in &mut keys {
                        key.0 = key.0.checked_add(offset)?;
                    }
                    Some(keys)
                })
            } else {
                None
            }
        } else if remap {
            prop.static_value().and_then(|v| v.first().copied()).map(|x| vec![(0, x)])
        } else {
            let tr = layer.transform(h.width.into(), h.height.into())?;
            Some(vec![(0, if name == "ADBE Opacity" { tr.opacity_percent.value } else { tr.rotation_degrees.value })])
        };
        let Some(expr) = super::literal::key_symbols(body, prop, layer, h) else {
            key_failure |= remap;
            return None;
        };
        let mut local = None;
        let result = clocked_scalar(p, layer, h, &expr, base, &mut local);
        if remap {
            issue = local;
        }
        result
    };
    if !spatial_only {
        if scan.remap.is_none()
            && let Some(keys) = load("ADBE Time Remapping")
            && keys.iter().all(|(_, v)| *v >= 0.)
        {
            scan.remap = Some(Remap::Ramp(keys));
            scan.projected |= 1;
        } else if scan.remap.is_none()
            && matches!(group.get("ADBE Time Remapping"),Some(PropNode::Property(prop)) if prop.expression_enabled()==Some(true))
        {
            scan.projected |= 32;
        }
        if scan.opacity.is_none()
            && let Some(keys) = load("ADBE Opacity")
            && keys.iter().all(|(_, v)| (0.0..=100.).contains(v))
        {
            scan.projected |= 2;
            scan.opacity = keys.first().map(|k| k.1);
            scan.opacity_keys = keys;
        }
    }
    if scan.rotation.is_none()
        && let Some(keys) = load("ADBE Rotate Z")
    {
        scan.projected |= 4;
        scan.rotation = keys.first().map(|k| k.1);
        scan.rotation_keys = keys;
    }
    if let Some(condition) = visibility {
        apply_visibility(scan, scope, condition);
    }
    scan.sampling_issue = issue;
    if key_failure {
        scan.projected |= 128;
    }
}

fn apply_visibility(scan: &mut Inspection, scope: Scope, condition: (String, bool)) {
    // A matte is sampled directly, without a live per-mask switch.
    // Preserve the evaluated numeric opacity. A switch lacking such a
    // projection must be reported by the matte reader, never set to 100.
    if matches!(scope, Scope::Matte) {
        let resolved = scan.projected & 2 != 0 && scan.opacity.is_some() && !scan.opacity_keys.is_empty();
        scan.fx_channels.insert(if resolved { "matte_switch_numeric" } else { "matte_switch_unresolved" });
        return;
    }
    scan.fx_channels.insert("opacity_switch");
    scan.fx_channels.insert(if condition.1 { "opacity_switch_on" } else { "opacity_switch_off" });
    scan.switches.push(condition);
    scan.opacity = Some(100.);
    scan.opacity_keys = vec![(0, 100.)];
    scan.projected |= 2;
}

#[test]
fn matte_switch_does_not_override_numeric_opacity() {
    let mut scan = Inspection::default();
    apply_visibility(&mut scan, Scope::Matte, ("enable".into(), true));
    assert!(scan.fx_channels.contains("matte_switch_unresolved"));
    assert_eq!(scan.opacity, None);
    let mut scan = Inspection::default();
    scan.opacity = Some(0.);
    scan.opacity_keys = vec![(0, 0.), (10, 100.)];
    scan.projected |= 2;
    apply_visibility(&mut scan, Scope::Matte, ("enable".into(), true));
    assert!(scan.fx_channels.contains("matte_switch_numeric"));
    assert_eq!(scan.opacity_keys, [(0, 0.), (10, 100.)]);
    assert!(scan.switches.is_empty());
    apply_visibility(&mut scan, Scope::Layer, ("enable".into(), true));
    assert_eq!(scan.opacity, Some(100.));
    assert_eq!(scan.switches.len(), 1);
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_complete_bounded_references_project_keys() {
        let parse = |s: &str| scalar(s, |r| (r.effect == Pick::Name("a") && r.param == Pick::Index(1)).then_some(vec![(0, 1.), (24, 2.)]));
        assert_eq!(parse(r#"comp("example").layer("controls").effect("a")(1).value * 3"#), Some(vec![(0, 3.), (24, 6.)]));
        assert_eq!(parse("thisComp.layer(2).effect('a')(1)"), parse("effect('a')(1)"));
        for bad in [
            "effect('a')(1)/0",
            "effect('a')(1); alert(1)",
            "effect('a')(1).valueAtTime(time)",
            "effect('a')(1) * 50001",
            "effect('a')(0)",
            "thisComp.layer(0).effect('a')(1)",
            "effect('a')(1)--3",
        ] {
            assert!(parse(bad).is_none());
        }
        assert_eq!(exactly([2, 2].into_iter()), None);
    }
}

#[test]
fn matte_paint_uses_percent_even_without_full_scale_keys() {
    let mut keys = [(0, 0.), (10, 1.), (20, 40.), (30, 0.5)];
    assert_eq!(paint_units(&mut keys), Some(()));
    assert_eq!(keys, [(0, 0.), (10, 0.01), (20, 0.4), (30, 0.005)]);
    for v in [-1., 101., f64::NAN] {
        assert!(paint_units(&mut [(0, v)]).is_none());
    }
    let mut layer = [(0, 1.)];
    assert_eq!(opacity_units(&mut layer), Some(()));
    assert_eq!(layer, [(0, 1.)]);
}

#[test]
fn group_opacity_units_need_an_unambiguous_range() {
    let mut ramp = [(0, 0.), (20, 25.), (50, 100.)];
    assert_eq!(opacity_units(&mut ramp), Some(()));
    assert_eq!(ramp, [(0, 0.), (20, 0.25), (50, 1.)]);
    assert!(opacity_units(&mut [(0, 12.)]).is_none());
    assert!(opacity_units(&mut [(0, f64::NAN)]).is_none());
}

#[test]
fn implicit_color_owner_uses_the_source_item_name() -> Result<(), crate::composition::Reason> {
    use crate::composition::Reason;
    let Some(dir) = craft_testkit::corpus::pinned(Some("CRAFT_MOGRT_NATIVE"), include_str!("../../tests/it/native.tsv")) else {
        return Ok(());
    };
    let data = std::fs::read(dir.join("Export4/Native27.mogrt")).map_err(|_| Reason::Graph)?;
    let report = crate::read(data.into(), &crate::Options::default()).map_err(|_| Reason::Graph)?;
    let Some(crate::Project::Aep { bytes, .. }) = &report.template.project else { return Err(Reason::Graph) };
    // Clear the layer name only in memory so the source name must resolve.
    let mut raw = bytes.to_vec();
    let locate = |input: &[u8]| {
        let file = craft_aep::parse(input).ok()?;
        let p = Project::new(&file)?;
        let (id, comps) = super::graph::index(&p, &report.template)?;
        let l = comps.get(&id)?.layers().find(|l| p.layer_source(l).and_then(|s| s.comp()).is_some())?;
        let owner = l.header()?.id;
        let name = p.layer_source(&l)?.display_name()?;
        let region = l
            .chunk()
            .child(b"Utf8")
            .and_then(|v| v.bytes())
            .filter(|v| !v.is_empty())
            .map(|s| (s.as_ptr() as usize - input.as_ptr() as usize, s.len()));
        Some((id, owner, name, region))
    };
    let (id, owner, name, region) = locate(&raw).ok_or(Reason::Graph)?;
    if let Some((start, len)) = region {
        raw[start..start + len].fill(0);
    }
    let file = craft_aep::parse(&raw).map_err(|_| Reason::Graph)?;
    let p = Project::new(&file).ok_or(Reason::Graph)?;
    let (_, comps) = super::graph::index(&p, &report.template).ok_or(Reason::Graph)?;
    let comp = comps.get(&id).ok_or(Reason::Graph)?;
    let layer = selected_layer(&p, comp, Pick::Name(&name)).map_err(|_| Reason::Graph)?;
    assert!(layer.name().is_none());
    assert_eq!(layer.header().ok_or(Reason::Graph)?.id, owner);
    assert!(selected_layer(&p, comp, Pick::Name("Not this layer")).is_err());
    Ok(())
}

// Accept only an unanimated formula reading one unique published checkbox
// and producing complementary full/zero opacity for the entire composition.
fn visibility_switch<'f, 'a>(p: &Project<'f, 'a>, layer: Layer<'f, 'a>, h: &CompHeader) -> Option<(String, bool)> {
    let PropNode::Property(prop) = layer.properties()?.find(&["ADBE Transform Group", "ADBE Opacity"])? else { return None };
    opacity_gate(p, layer, h, prop, 0)
}

pub(super) fn opacity_gate<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    prop: craft_aep::Property<'f, 'a>,
    depth: u8,
) -> Option<(String, bool)> {
    if depth > 4 || prop.is_animated() || prop.expression_enabled() != Some(true) {
        return None;
    }
    let raw = prop.expression().filter(|v| v.len() <= 4096)?;
    if let Some((None, pick, expr)) = clean_color_expression(&raw).as_deref().and_then(opacity_expression) {
        let (src, _) = owner(p, layer, h, None, Some(pick))?;
        let PropNode::Property(field) = src.properties()?.find(&["ADBE Transform Group", "ADBE Opacity"])? else { return None };
        let (id, on) = opacity_gate(p, src, h, field, depth + 1)?;
        return Some((id, gate_polarity(&expr, on)?));
    }
    if !raw.contains("effect(") {
        return None;
    }
    let body = alias::expand(&raw)?;
    let mut id = None;
    let mut reads = 0;
    let mut probe = |value| {
        let keys = numeric::project(
            &body,
            (h.time_base.timescale, h.time_base.frame_duration, i32::try_from(h.duration_units).ok()?),
            &mut None,
            None,
            &[],
            |r| {
                reads += 1;
                if reads > 8 {
                    return None;
                }
                let (owner, v, slot) = static_field(p, layer, r).ok()?;
                if v.kind != craft_aep::ParamKind::Checkbox
                    || v.index != 1
                    || v.is_animated()
                    || v.stored().is_some_and(|x| x.expression_enabled() == Some(true))
                {
                    return None;
                }
                let comp = p.all_items().into_iter().find_map(|item| {
                    item.comp()?
                        .layers()
                        .take(128)
                        .any(|l| l.chunk().as_chunk().zip(owner.chunk().as_chunk()).is_some_and(|(a, b)| std::ptr::eq(a, b)))
                        .then(|| item.id())
                        .flatten()
                })?;
                let key = super::metrics::switch_id((comp, owner.header()?.id, slot))?;
                if id.as_ref().is_some_and(|old| old != &key) {
                    return None;
                }
                id = Some(key);
                Some(vec![(0, value)])
            },
        )?;
        let first = keys.first()?.1;
        keys.iter().all(|k| k.1 == first).then_some(first)
    };
    let on = match (probe(0.)?, probe(1.)?) {
        (0., 100.) => true,
        (100., 0.) => false,
        _ => return None,
    };
    Some((id?, on))
}

fn gate_polarity(expr: &str, on: bool) -> Option<bool> {
    let compact: String = expr.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    match compact.as_str() {
        "value" => Some(on),
        "100-value" => Some(!on),
        _ => None,
    }
}

#[test]
fn opacity_reference_preserves_only_full_switches() {
    assert_eq!(gate_polarity("100 - value", true), Some(false));
    assert_eq!(gate_polarity("100 - value", false), Some(true));
    assert_eq!(gate_polarity("value", false), Some(false));
    assert_eq!(gate_polarity("50 - value", true), None);
}
