//! Resolve a complete checkbox expression against its published panel target.
//! Never infer an expression dependency from adjacency or a display label.
use super::{Channel, ReadReport, controllers, graph, text_tracks};
use crate::{Project, Role, Value};
use craft_aep::{Layer, ParamKind, PropNode};

/// Only ordinals and closed categories leave the reader. A scale expression
/// describes a single destination and never establishes a global pivot.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwitchBinding {
    pub text: Option<u32>,
    pub switch: Option<u32>,
    pub status: &'static str,
    pub syntax: &'static str,
    /// The unparented root transform has a static center and zero rotation.
    pub centered: bool,
    pub scope: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<&'static str>,
    /// Local effect pivot and source size in layer pixels. Never serialized.
    #[serde(skip)]
    pub local: Option<[[f64; 2]; 2]>,
    #[serde(skip)]
    pub target: Option<(u32, u32, Vec<u32>)>,
}
impl SwitchBinding {
    /// Test a source layer, a same-composition descendant, or a nested instance.
    pub fn affects(&self, layer: &super::Layer) -> bool {
        let Some((owner, target, descendants)) = &self.target else { return false };
        if self.scope == "shape_effect" {
            // Geometry2 acts on all paths emitted by this exact shape. It
            // does not affect other layers parented to the same source.
            return layer.composition == *owner && layer.id == *target && layer.nested_groups().is_empty();
        }
        let matches = |cid, id| *owner == cid && (*target == id || descendants.contains(&id));
        matches(layer.composition, layer.id) || layer.nested_groups().iter().any(|v| matches(v.0, v.1))
    }
}
// Prove an axis change from the complete two-state or four-state truth table.
// This formula accepts only static, unanimated controls and explicit sign
// changes. A checkbox that also changes size or controls both axes is rejected.
fn axes(body: &str, refs: &[u32]) -> Option<Vec<(u32, &'static str)>> {
    let mut ids = Vec::new();
    for &i in refs {
        if !ids.contains(&i) {
            ids.push(i)
        }
    }
    if !(1..=2).contains(&ids.len())
        || body.contains(['@', '\x60', '\'', '"'])
        || body
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .any(|s| matches!(s, "time" | "frameDuration" | "value" | "framesToTime" | "timeToFrames"))
    {
        return None;
    }
    let mut table = Vec::new();
    for bits in 0..(1usize << ids.len()) {
        let mut stmt = body.trim_ascii().trim_end_matches(';').to_owned();
        for (index, id) in refs.iter().enumerate() {
            let on = bits & (1 << ids.iter().position(|x| x == id)?) != 0;
            stmt = stmt.replace(&format!("~{index}~"), if on { "(1)" } else { "(0)" });
        }
        // A 2D scale may return an explicit unchanged third component.
        if let Some((head, z)) = stmt.rsplit_once(',')
            && z.trim_ascii_end().strip_suffix(']').is_some_and(|v| v.trim_ascii() == "100")
            && head.rsplit_once(';').map_or(head, |v| v.1).matches(',').count() == 1
            && head.rsplit_once(';').map_or(head, |v| v.1).rsplit_once(',').is_some_and(|(x, _)| x.matches('(').count() == x.matches(')').count())
        {
            stmt = format!("{head}]");
        }
        table.push(controllers::constant_pair(&stmt)?);
    }
    if table[0] != [100., 100.] {
        return None;
    }
    let mut out = Vec::new();
    for (i, id) in ids.into_iter().enumerate() {
        let axis = match table[1 << i] {
            [-100., 100.] => 0,
            [100., -100.] => 1,
            _ => return None,
        };
        if table.iter().enumerate().any(|(bits, xy)| xy[axis] != if bits & (1 << i) == 0 { 100. } else { -100. }) {
            return None;
        }
        out.push((id, if axis == 0 { "horizontal_scale" } else { "vertical_scale" }));
    }
    Some(out)
}
fn root_centered(comp: &craft_aep::Comp<'_, '_>, layer: Layer<'_, '_>) -> Option<bool> {
    use craft_aep::ValueSource::{Default, Stored};
    let h = layer.header()?;
    let c = comp.header()?;
    if h.is_three_d() || h.parent_id.is_some() {
        return None;
    }
    let t = layer.transform(c.width.into(), c.height.into())?;
    if !matches!(t.position.source, Default | Stored) || !matches!(t.rotation_degrees.source, Default | Stored) || t.rotation_degrees.value != 0. {
        return None;
    }
    let xfm = layer.properties()?;
    for k in ["ADBE Position", "ADBE Position_0", "ADBE Position_1", "ADBE Rotate Z"] {
        if let Some(PropNode::Property(p)) = xfm.find(&["ADBE Transform Group", k])
            && (p.is_animated() || p.expression_enabled() == Some(true))
        {
            return None;
        }
    }
    Some(t.position.value == [f64::from(c.width) / 2., f64::from(c.height) / 2., 0.])
}

fn variable(x: &str) -> Option<&str> {
    let x = x.trim_ascii();
    let x = ["var ", "let ", "const "].iter().find_map(|k| x.strip_prefix(k)).unwrap_or(x).trim_ascii();
    (x.len() <= 64
        && x.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && x.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !matches!(x, "thisLayer" | "text" | "value" | "thisProperty" | "true" | "false" | "if" | "else" | "effect" | "time" | "comp" | "thisComp"))
    .then_some(x)
}

fn trim_end(s: &str) -> &str {
    let s = s.trim_ascii();
    s.strip_suffix(';').unwrap_or(s).trim_ascii_end()
}

fn plain_text(s: &str, alias: Option<&str>) -> bool {
    let s = s.trim_ascii();
    let s = s.strip_suffix(".toString()").unwrap_or(s).trim_ascii();
    Some(s) == alias
        || matches!(
            s,
            "value"
                | "value.text"
                | "text.sourceText"
                | "text.sourceText.value"
                | "text.sourceText.value.text"
                | "thisLayer.text.sourceText"
                | "thisLayer.text.sourceText.value"
                | "thisProperty.value"
                | "thisProperty.value.text"
        )
}

fn text_branch<'a>(s: &'a str, alias: Option<&str>) -> Option<(bool, Option<&'a str>)> {
    let s = trim_end(s);
    let s = if s.starts_with('{') { trim_end(s.strip_prefix('{')?.strip_suffix('}')?) } else { s };
    let (output, s) = if let Some((lhs, rhs)) = s.split_once('=') { (Some(variable(lhs)?), rhs.trim_ascii()) } else { (None, s) };
    let upper = s.strip_suffix(".toUpperCase()");
    plain_text(upper.unwrap_or(s), alias).then_some((upper.is_some(), output))
}

fn predicate(s: &str, gate: &str) -> Option<bool> {
    let pred = s.trim_ascii();
    let pred = pred.strip_prefix('(').and_then(|t| t.strip_suffix(')')).unwrap_or(pred).trim_ascii();
    if pred.strip_prefix('!').is_some_and(|x| x.trim_ascii() == gate) {
        return Some(false);
    }
    if let Some(rest) = pred.strip_prefix(gate) {
        let rest = rest.trim_ascii_start();
        if rest.is_empty() {
            return Some(true);
        }
        let (op, val) =
            ["!==", "===", "!=", "==", ">=", "<=", ">", "<"].into_iter().find_map(|op| Some((op, rest.strip_prefix(op)?.trim_ascii())))?;
        match (op, val) {
            ("==" | "===" | ">=", "1") | ("==", "true") | ("!=" | "!==" | ">", "0") | ("!=", "false") => Some(true),
            ("==" | "===" | "<=", "0") | ("==", "false") | ("!=" | "!==" | "<", "1") | ("!=", "true") => Some(false),
            _ => None,
        }
    } else {
        let (n, right) = pred.split_once("==")?;
        (right.trim_ascii() == gate).then_some(match n.trim_ascii() {
            "1" => true,
            "0" => false,
            _ => return None,
        })
    }
}

// Exact case alternatives. Never execute expressions or accept extra statements.
// An assignment is valid only when both branches assign the same output, or
// when the untouched path retains the previously declared source string.
fn polarity(s: &str) -> Result<bool, &'static str> {
    let mut s = trim_end(s);
    let mut gate = "@";
    let mut alias = None;
    for _ in 0..2 {
        if s.starts_with("if") || s.starts_with('@') {
            break;
        }
        let Some((prefix, tail)) = s.split_once([';', '\r', '\n']) else { break };
        let Some((lhs, rhs)) = prefix.split_once('=') else { break };
        if rhs.starts_with('=') || prefix.contains('?') {
            break;
        }
        let name = variable(lhs).ok_or("case_variable")?;
        if name == gate || Some(name) == alias {
            return Err("case_duplicate");
        }
        if rhs.trim_ascii() == "@" && gate == "@" {
            gate = name
        } else if alias.is_none() && plain_text(rhs, None) {
            alias = Some(name)
        } else {
            return Err("case_assignment");
        }
        s = tail.trim_ascii();
    }
    let mut output = None;
    let (cond, a, b) = if let Some(rest) = s.strip_prefix("if").map(str::trim_ascii_start).and_then(|x| x.strip_prefix('(')) {
        let (cond, mut tail) = rest.split_once(')').ok_or("case_condition")?;
        if let Some((pair, end)) = tail.rsplit_once('}') {
            let end = end.trim_ascii().trim_start_matches(';').trim_ascii();
            if !end.is_empty() && !end.starts_with("else") {
                output = Some(variable(end).ok_or("case_suffix")?);
                tail = &tail[..pair.len() + 1];
            }
        }
        if let Some((a, b)) = tail.split_once("else") { (cond, a, Some(b)) } else { (cond, tail, None) }
    } else {
        let (cond, pair) = s.split_once('?').ok_or("case_statement")?;
        let (a, b) = pair.split_once(':').ok_or("case_conditional")?;
        (cond, a, Some(b))
    };
    let truth = predicate(cond, gate).ok_or("case_predicate")?;
    let (yes, lhs) = text_branch(a, alias).ok_or("case_true_branch")?;
    if output.is_some() && lhs != output {
        return Err("case_output");
    }
    let no = if let Some(b) = b {
        let (no, rhs) = text_branch(b, alias).ok_or("case_false_branch")?;
        if lhs != rhs {
            return Err("case_branch_outputs");
        }
        no
    } else if output.is_some() && output == alias {
        false
    } else {
        return Err("case_missing_else");
    };
    if yes == no {
        return Err("case_constant");
    }
    Ok(if truth { yes } else { no })
}

// A Geometry2 scale axis is a scalar percentage, separate from layer
// Transform. Only a true sign inversion about neutral 100% is supported.
fn signed_effect(body: &str, inputs: &[u32]) -> Option<u32> {
    let id = *inputs.first()?;
    if !inputs.iter().all(|&n| n == id)
        || body
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .any(|word| matches!(word, "time" | "frameDuration" | "framesToTime" | "timeToFrames"))
    {
        return None;
    }
    for (sub, expected) in [("(0)", 100.), ("(1)", -100.)] {
        let mut s = body.to_string();
        for i in 0..inputs.len() {
            s = s.replace(&format!("~{i}~"), sub)
        }
        if controllers::constant_scalar(&s)? != expected {
            return None;
        }
    }
    Some(id)
}

fn static_effect(params: &[craft_aep::EffectParam<'_, '_>], field: &str) -> Option<craft_aep::ParamValue> {
    let mut found = params.iter().filter(|v| v.match_name.strip_prefix("ADBE Geometry2-") == Some(field));
    let v = found.next()?;
    if found.next().is_some() || v.is_animated() || v.stored().is_some_and(|s| s.expression_enabled() == Some(true)) {
        return None;
    }
    v.value()
}

// Geometry2 uses the AV source size for precomps and the owning canvas
// for shape layers. Apply the effect before layer motion in both cases.
fn effect_pivot<'f, 'a>(
    project: &craft_aep::Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    params: &[craft_aep::EffectParam<'f, 'a>],
    comps: &graph::Index<'f, 'a>,
    root: u32,
    checks: &mut Vec<&'static str>,
) -> Result<[[f64; 2]; 2], &'static str> {
    use craft_aep::{LayerType, ParamValue as V};
    let h = layer.header().ok_or("layer_header")?;
    match h.layer_type {
        LayerType::Av => (),
        LayerType::Text => checks.push("text_layer"),
        LayerType::Shape => (),
        LayerType::Light => checks.push("light_layer"),
        LayerType::Camera => checks.push("camera_layer"),
        _ => checks.push("other_layer"),
    }
    if h.is_adjustment() {
        checks.push("adjustment")
    }
    if h.is_null_object() {
        checks.push("null_object")
    }
    if !h.is_enabled() {
        checks.push("layer_disabled")
    }
    if h.is_guide() {
        checks.push("guide")
    }
    if !h.is_effects_enabled() {
        checks.push("layer_effects_disabled")
    }
    let size = if h.layer_type == LayerType::Shape {
        // Reuse geometry::apply's root vector convention. Native paths and
        // gradients use layer-local pixels before the layer transform.
        comps.get(&root).and_then(|c| c.header()).map(|h| (u32::from(h.width), u32::from(h.height)))
    } else {
        if !h.source_id.is_some_and(|id| comps.contains_key(&id)) {
            checks.push("not_precomp")
        }
        project.layer_source_size(&layer)
    };
    match size {
        None => checks.push("source_size"),
        Some((w, h)) if !(1..=32768).contains(&w) || !(1..=32768).contains(&h) => checks.push("size_limit"),
        _ => (),
    }
    if !matches!(static_effect(params, "0011"), Some(V::Bool(false))) {
        checks.push("uniform_or_dynamic")
    }
    if !matches!(static_effect(params, "0005"), Some(V::Number(0.))) {
        checks.push("skew_or_dynamic")
    }
    if !matches!(static_effect(params, "0007"), Some(V::Number(0.))) {
        checks.push("rotation_or_dynamic")
    }
    let point = |id| if let Some(V::Point(p)) = static_effect(params, id) { Some(p) } else { None };
    let anchor = point("0001");
    let position = point("0002");
    if anchor.is_none() {
        checks.push("effect_anchor")
    }
    if position.is_none() {
        checks.push("effect_position")
    }
    if matches!((anchor,position),(Some(a),Some(p)) if a!=p) {
        checks.push("translated_effect")
    }
    if h.is_three_d() {
        checks.push("three_d")
    }
    if let Some(&reason) = checks.first() {
        return Err(reason);
    }
    let (w, h) = size.ok_or("source_size")?;
    local_pivot(position.ok_or("effect_position")?, [w, h]).ok_or("pivot_limit")
}

fn local_pivot(position: [f64; 2], size: [u32; 2]) -> Option<[[f64; 2]; 2]> {
    let size = size.map(f64::from);
    let pivot = [position[0] * size[0], position[1] * size[1]];
    pivot.iter().all(|x| x.abs() <= 100000.).then_some([pivot, size])
}

// Replace each literal effect read with a placeholder only after the owner,
// checkbox type, property slot and published identity have been verified.
fn resolve<'f, 'a>(
    project: &craft_aep::Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    raw: &str,
    lookup: &impl Fn(Layer<'f, 'a>, usize) -> Option<u32>,
    budget: &mut u16,
    out: &mut SwitchBinding,
) -> Option<Vec<(u32, &'static str)>> {
    let source = controllers::expand_aliases(raw)?;
    if source.contains(['@', '~', '\x60']) {
        return None;
    }
    let mut rest = source.as_str();
    let mut body = String::new();
    let mut inputs = Vec::new();
    while !rest.is_empty() {
        if let Some(comment) = rest.strip_prefix("//") {
            rest = &comment[comment.find(['\r', '\n']).unwrap_or(comment.len())..];
            body.push(' ');
            continue;
        }
        if let Some(comment) = rest.strip_prefix("/*") {
            rest = &comment[comment.find("*/")? + 2..];
            body.push(' ');
            continue;
        }
        let ident = |x: char| x.is_ascii_alphanumeric() || matches!(x, '_' | '$');
        if rest.starts_with(['e', 't', 'c'])
            && !body.ends_with(ident)
            && !body.trim_ascii_end().ends_with('.')
            && let Some((r, tail)) = controllers::reference(rest)
            && !tail.starts_with(ident)
        {
            *budget = budget.checked_sub(1)?;
            if inputs.len() >= 8 {
                return None;
            }
            out.status = "unresolved_target";
            let (owner, field, slot) = controllers::static_field(project, layer, r).ok()?;
            out.status = "non_checkbox";
            if field.kind != ParamKind::Checkbox
                || field.index != 1
                || field.match_name != "ADBE Checkbox Control-0001"
                || owner.effects().get(slot)?.match_name() != "ADBE Checkbox Control"
                || field.is_animated()
                || field.stored().is_some_and(|x| x.expression_enabled() == Some(true))
            {
                return None;
            }
            out.status = "unpublished_checkbox";
            let key = lookup(owner, slot)?;
            out.switch = Some(key);
            out.status = "partial_syntax";
            if out.text.is_some() {
                body.push('@')
            } else {
                body.push_str(&format!("~{}~", inputs.len()))
            }
            inputs.push(key);
            rest = tail;
        } else {
            let ch = rest.chars().next()?;
            if matches!(ch, '\'' | '"') {
                return None;
            }
            body.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    let first = *inputs.first()?;
    out.switch = inputs.iter().all(|key| *key == first).then_some(first);
    if out.text.is_some() {
        if inputs.len() != 1 {
            out.status = "multiple_sources";
            return None;
        }
        out.status = match polarity(&body) {
            Ok(true) => "uppercase",
            Ok(false) => "inverted_case",
            Err(issue) => issue,
        };
        return None;
    }
    out.status = if out.switch.is_some() { "unresolved_scale" } else { "multiple_sources" };
    if matches!(out.syntax, "height" | "width" | "unit_width" | "unit_height") {
        if out.syntax.starts_with("unit_") {
            body = body.replace("value", "(100)")
        }
        let id = signed_effect(&body, &inputs)?;
        return Some(vec![(id, if out.syntax.ends_with("width") { "horizontal_scale" } else { "vertical_scale" })]);
    }
    axes(&body, &inputs)
}

fn inspect(report: &ReadReport) -> Option<Vec<SwitchBinding>> {
    let t = &report.template;
    let Project::Aep { bytes, .. } = t.project.as_ref()? else { return None };
    if bytes.len() > 16 << 20 || t.items.len() > 512 || t.kind != crate::Kind::AfterEffects {
        return None;
    }
    let file = craft_aep::parse_with_limits(bytes, text_tracks::LIMITS).ok()?;
    let project = craft_aep::Project::new(&file)?;
    let links = text_tracks::linked(&project, t, false)?;
    let (root, comps) = graph::index(&project, t)?;
    let mut destinations = std::collections::BTreeMap::new();
    for (&cid, c) in &comps {
        for layer in c.layers() {
            if destinations.len() >= 1024 || destinations.insert((cid, layer.header()?.id), layer).is_some() {
                return None;
            }
        }
    }
    let lookup = |owner: Layer<'_, '_>, slot| {
        t.items.iter().find_map(|item| {
            let target = links.get(&item.id)?;
            if item.hidden
                || !matches!(item.role, Role::Editable { default: Value::Checkbox(_), .. })
                || target.channel != (Channel::CheckboxSource { effect: slot })
            {
                return None;
            }
            let l = destinations.get(&(target.composition, target.layer))?;
            std::ptr::eq(l.chunk().as_chunk()?, owner.chunk().as_chunk()?).then_some(item.source_index)
        })
    };
    let descendants = |cid: u32, id: u32| -> Option<Vec<u32>> {
        let mut children = Vec::new();
        for other in comps.get(&cid)?.layers() {
            let h = other.header()?;
            let mut pid = h.parent_id;
            let mut depth = 0;
            while let Some(p) = pid {
                depth += 1;
                if depth > 16 {
                    return None;
                }
                if p == id {
                    children.push(h.id);
                    break;
                }
                pid = destinations.get(&(cid, p))?.header()?.parent_id;
            }
        }
        Some(children)
    };
    let mut result = Vec::new();
    let mut blockers = std::collections::BTreeSet::new();
    let mut budget = 256;
    let mut effect_budget = 512usize;
    let mut auxiliary = 128u16;
    for (&(cid, id), &layer) in &destinations {
        // Effect-local geometry affects this layer's pixels, never the
        // transform descendants of this layer. Adjustment stacks require a
        // different destination set and therefore cannot claim a direct link.
        let effects = layer.effects();
        if effects.len() > 128 {
            return None;
        }
        for fx in effects.iter().filter(|f| f.enabled() == Some(true)) {
            if effect_budget == 0 {
                blockers.insert(("effect", "scan_limit", None));
                break;
            }
            effect_budget -= 1;
            let params = project.effect_params(fx);
            if fx.match_name() != "ADBE Geometry2" {
                // A checkbox reference outside layer Scale is not evidence
                // for any particular transform. Preserve a category only.
                let syntax = match fx.match_name() {
                    "ADBE Mirror" => "mirror_effect",
                    "ADBE Transform" | "ADBE Geometry" => "transform_effect",
                    "ADBE Slider Control" | "ADBE Checkbox Control" | "ADBE Point Control" => "controller_effect",
                    _ => "other_effect",
                };
                for v in params.iter().take(128) {
                    if auxiliary == 0 {
                        break;
                    }
                    let Some(p) = v.stored().filter(|v| v.expression_enabled() == Some(true)) else { continue };
                    let Some(raw) = p.expression().filter(|s| s.len() <= 4096 && s.contains("effect")) else { continue };
                    let mut info = SwitchBinding {
                        text: None,
                        switch: None,
                        status: "effect_syntax",
                        syntax,
                        centered: false,
                        scope: "none",
                        checks: vec![],
                        local: None,
                        target: None,
                    };
                    let _ = resolve(&project, layer, &raw, &lookup, &mut auxiliary, &mut info);
                    if let Some(index) = info.switch {
                        blockers.insert((syntax, "unscoped_reference", Some(index)));
                    }
                }
                continue;
            }
            let mut checks = Vec::new();
            let pivot = if cid != root {
                Err("nested_effect")
            } else if effects.iter().filter(|e| e.enabled() == Some(true) && e.match_name() == "ADBE Geometry2").count() != 1 {
                Err("effect_stack")
            } else {
                effect_pivot(&project, layer, &params, &comps, root, &mut checks)
            };
            for v in &params {
                let axis = match v.match_name.as_str() {
                    "ADBE Geometry2-0003" => "height",
                    "ADBE Geometry2-0004" => "width",
                    _ => continue,
                };
                let Some(p) = v.stored() else { continue };
                if p.expression_enabled() != Some(true) {
                    continue;
                }
                let Some(raw) = p.expression().filter(|s| s.len() <= 4096) else { continue };
                let syntax = match (cid == root, axis, layer.header()?.is_adjustment()) {
                    (_, "height", true) => "adjustment_height",
                    (_, _, true) => "adjustment_width",
                    (true, "height", false) => "root_height",
                    (true, _, false) => "root_width",
                    (_, "height", false) => "nested_height",
                    _ => "nested_width",
                };
                if p.is_animated()
                    || params.iter().filter(|p| p.match_name == v.match_name).count() != 1
                    || p.chunk().children().filter(|n| n.is(b"Utf8")).count() != 1
                {
                    blockers.insert((syntax, "dynamic_or_ambiguous", None));
                    continue;
                }
                if budget == 0 || result.len() >= 64 {
                    return None;
                }
                let scalar = if matches!(v.value(), Some(craft_aep::ParamValue::Number(100.))) {
                    if axis == "height" { "unit_height" } else { "unit_width" }
                } else {
                    axis
                };
                let mut info = SwitchBinding {
                    text: None,
                    switch: None,
                    status: "effect_syntax",
                    syntax: scalar,
                    centered: false,
                    scope: "none",
                    checks: vec![],
                    local: None,
                    target: None,
                };
                if let Some(axes) = resolve(&project, layer, &raw, &lookup, &mut budget, &mut info) {
                    let [(ordinal, status)] = axes.as_slice() else { continue };
                    result.push(SwitchBinding {
                        text: None,
                        switch: Some(*ordinal),
                        status: *status,
                        syntax,
                        centered: false,
                        scope: pivot.err().unwrap_or(if layer.header()?.layer_type == craft_aep::LayerType::Shape {
                            "shape_effect"
                        } else {
                            "local_effect"
                        }),
                        checks: checks.clone(),
                        local: pivot.ok(),
                        target: Some((cid, id, vec![])),
                    });
                } else {
                    blockers.insert((syntax, info.status, info.switch));
                }
            }
        }

        let text = t
            .items
            .iter()
            .find(|i| links.get(&i.id).is_some_and(|t| t.composition == cid && t.layer == id && t.channel == Channel::Text))
            .map(|i| i.source_index);
        let scale = layer
            .properties()
            .and_then(|g| g.find(&["ADBE Transform Group", "ADBE Scale"]))
            .and_then(|p| if let PropNode::Property(prop) = p { Some(prop) } else { None });
        for (target, prop) in [(text, text.and_then(|_| layer.source_text_property())), (None, scale)] {
            let Some(p) = prop else { continue };
            let Some(raw) = p.expression() else { continue };
            let zone = if cid == root { "root_scale" } else { "nested_scale" };
            let reject = if raw.len() > 4096 {
                Some("expression_limit")
            } else if p.expression_enabled() != Some(true) {
                Some("disabled")
            } else if p.chunk().children().filter(|n| n.is(b"Utf8")).count() != 1 {
                Some("ambiguous_expression")
            } else if p.is_animated() {
                Some("animated")
            } else if target.is_none() && layer.header()?.is_three_d() {
                Some("three_d")
            } else if !raw.contains("effect") {
                Some(if raw.contains("parent") {
                    "parent_link"
                } else if raw.contains("layer(") {
                    "layer_link"
                } else {
                    "no_effect_read"
                })
            } else {
                None
            };
            if let Some(status) = reject {
                if target.is_none() {
                    blockers.insert((zone, status, None));
                }
                continue;
            }
            if target.is_some() && layer.text_document_count() != 1 {
                continue;
            }
            if result.len() >= 64 || budget == 0 {
                return None;
            }
            let syntax = if raw.contains('?') {
                "conditional"
            } else if raw.contains("if") {
                "branch"
            } else {
                "other"
            };
            let mut info = SwitchBinding {
                text: target,
                switch: None,
                status: "syntax",
                syntax,
                centered: false,
                scope: "none",
                checks: vec![],
                local: None,
                target: None,
            };
            // Only admit component reads at an unanimated unit scale.
            let normalized;
            let code = if target.is_none()
                && raw.contains("value")
                && comps.get(&cid)?.header().and_then(|c| layer.transform(c.width.into(), c.height.into())).is_some_and(|v| {
                    matches!(v.scale_percent.source, craft_aep::ValueSource::Stored | craft_aep::ValueSource::Default)
                        && v.scale_percent.value[..2] == [100., 100.]
                })
                && !raw.contains(['\'', '"'])
            {
                normalized = raw.replace("value[0]", "(100)").replace("value[1]", "(100)");
                &normalized
            } else {
                &raw
            };
            if let Some(axes) = resolve(&project, layer, code, &lookup, &mut budget, &mut info) {
                info.centered = cid == root && root_centered(comps.get(&cid)?, layer) == Some(true);
                let Some(children) = descendants(cid, id) else {
                    blockers.insert((zone, "invalid_parent_chain", None));
                    continue;
                };
                info.target = Some((cid, id, children));
                for (index, status) in axes {
                    if result.len() >= 64 {
                        return None;
                    }
                    result.push(SwitchBinding { switch: Some(index), status, ..info.clone() })
                }
            } else if target.is_some() {
                result.push(info)
            } else {
                blockers.insert((zone, info.status, info.switch));
            }
            if budget == 0 {
                return None;
            }
        }
    }
    for (syntax, status, switch) in blockers.into_iter().take(64) {
        result.push(SwitchBinding { text: None, switch, status, syntax, centered: false, scope: "none", checks: vec![], local: None, target: None })
    }
    result.sort_by_key(|v| (v.text, v.switch, v.status, v.syntax, v.centered));
    Some(result)
}

/// Independent diagnostics for published case and per-layer scale switches.
pub fn switch_bindings(report: &ReadReport) -> Vec<SwitchBinding> {
    inspect(report).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn points_remain_in_instance_space() {
        let small = local_pivot([0.25, 0.75], [250, 240]).unwrap();
        let large = local_pivot([0.25, 0.75], [500, 720]).unwrap();
        assert_eq!(large[0], [2. * small[0][0], 3. * small[0][1]]);
        assert!(local_pivot([f64::NAN, 1.], [250, 240]).is_none());
    }
    #[test]
    fn effect_axis_requires_complete_unit_mirror() {
        assert_eq!(signed_effect("~0~ ? -100 : 100", &[9]), Some(9));
        assert_eq!(signed_effect("if (~0~) { -100; } else { 100; }", &[9]), Some(9));
        assert!(signed_effect("~0~ ? -90 : 100", &[9]).is_none());
        assert!(signed_effect("~0~ ? -100 : 100+time", &[9]).is_none());
        assert!(signed_effect("~0~ ? -100 : 100", &[9, 11]).is_none());
    }
    #[test]
    fn signed_axes_require_independent_complementary_changes() {
        let direct = "[~0~ ? -100 : 100, ~1~ ? -100 : 100]";
        assert_eq!(axes(direct, &[7, 1]), Some(vec![(7, "horizontal_scale"), (1, "vertical_scale")]));
        assert_eq!(axes(direct, &[7, 7]), None);
        assert_eq!(axes("[100 - 200*~0~, 100, 100]", &[1]), Some(vec![(1, "horizontal_scale")]));
        assert_eq!(axes("[~0~ ? -90 : 100, 100]", &[7]), None);
        assert_eq!(axes("[~0~ ? -100 : 100, time]", &[7]), None);
    }
    #[test]
    fn uppercase_requires_complementary_whole_branches() {
        assert_eq!(polarity("@ ? value.toUpperCase() : value;"), Ok(true));
        assert_eq!(polarity("var x = @; if(x == 0) { value; } else {value.toString().toUpperCase();}"), Ok(true));
        assert_eq!(polarity("!@ ? value.toUpperCase() : value"), Ok(false));
        assert_eq!(polarity("var label=text.sourceText; var x=@; if(x>0){label=label.toUpperCase();} label;"), Ok(true));
        assert_eq!(polarity("if (@ == true) text.sourceText.toUpperCase(); else value.text;"), Ok(true));
        for invalid in [
            "@ ? value : value",
            "@ ? value.toUpperCase() : value;call()",
            "@+1?value.toUpperCase():value",
            "x=@; if(y) value.toUpperCase() else value",
            "value=@;value?value.toUpperCase():value",
        ] {
            assert!(polarity(invalid).is_err());
        }
    }
}
