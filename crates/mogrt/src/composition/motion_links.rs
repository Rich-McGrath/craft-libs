//! Typed, bounded links between published motion controls and layer transforms.
//! A reference in a larger expression is evidence of a dependency only.
use super::{bindings::number, controllers, graph};
use crate::{Role, Value};
use craft_aep::{Node, ParamKind, PropNode};
use std::collections::HashMap;
use std::sync::Arc;
#[path = "motion_affine.rs"]
mod affine;

#[derive(Debug, Default)]
struct Clocks {
    root: u32,
    spaces: HashMap<(u32, u32), (u32, [f64; 7])>,
    edges: HashMap<(u32, u32), (u32, f64, f64)>,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MotionLink {
    pub source_index: u32,
    pub kind: &'static str,
    pub slot: usize,
    pub targets: Vec<MotionTarget>,
}

#[derive(Debug, serde::Serialize)]
pub struct MotionTarget {
    #[serde(skip)]
    pub composition: u32,
    #[serde(skip)]
    pub layer: u32,
    pub channel: &'static str,
    pub formula: &'static str,
    pub root: bool,
    pub parented: bool,
    /// Per-unit slider delta is offset + slope * local composition seconds.
    #[serde(skip)]
    pub x_delta: Option<[f64; 2]>,
    /// Closed categories only. Formula coefficients and layer values stay
    /// inside the reader and are never exported to diagnostic records.
    pub baseline: &'static str,
    #[serde(skip)]
    x_residual: Option<[f64; 2]>,
    #[serde(skip)]
    parent_angle: Option<f64>,
    #[serde(skip)]
    pub parent: Option<u32>,
    #[serde(skip)]
    pub origin: Option<[f64; 2]>,
    /// Local horizontal and vertical scale in percent, only if static.
    #[serde(skip)]
    pub scale: Option<[f64; 2]>,
    #[serde(skip)]
    pub anchor: Option<[f64; 2]>,
    #[serde(skip)]
    clocks: Arc<Clocks>,
    /// Diagnostic families. These cannot establish the expression's result.
    pub operators: Vec<&'static str>,
    #[serde(skip)]
    descendants: Vec<u32>,
}
fn matrix([x, y, u, v, sx, sy, angle]: [f64; 7]) -> Option<[f64; 6]> {
    if [x, y, u, v, sx, sy, angle].iter().any(|n| !n.is_finite() || n.abs() > 100_000.)
        || sx == 0.
        || sy == 0.
        || sx.abs() > 1000.
        || sy.abs() > 1000.
    {
        return None;
    }
    let (sin, cos) = angle.to_radians().sin_cos();
    let (a, b, c, d) = (sx * cos / 100., sx * sin / 100., -sy * sin / 100., sy * cos / 100.);
    Some([a, b, c, d, x - a * u - c * v, y - b * u - d * v])
}

fn concatenate([a, b, c, d, e, f]: [f64; 6], [u, v, w, x, y, z]: [f64; 6]) -> Option<[f64; 6]> {
    let m = [a * u + c * v, b * u + d * v, a * w + c * x, b * w + d * x, a * y + c * z + e, b * y + d * z + f];
    m.iter().all(|n| n.abs() <= 1e6).then_some(m)
}

// A fallback space is valid only when every transform is demonstrably
// static. Never interpret guessed dimensions as the source anchor.
fn static_av(layer: craft_aep::Layer<'_, '_>, outer: &craft_aep::CompHeader, source: &craft_aep::CompHeader) -> Option<[f64; 7]> {
    let h = layer.header()?;
    if h.parent_id.is_some()
        || h.is_three_d()
        || h.is_auto_oriented()
        || h.collapses_transformations()
        || h.is_adjustment()
        || h.is_null_object()
        || [outer.width, outer.height, source.width, source.height].contains(&0)
    {
        return None;
    }
    let props = layer.properties()?;
    for name in ["ADBE Position", "ADBE Scale", "ADBE Rotate Z", "ADBE Anchor Point"] {
        match props.find(&["ADBE Transform Group", name]) {
            None => {}
            Some(PropNode::Property(pr)) if !pr.is_animated() && pr.expression_enabled() != Some(true) => {}
            _ => return None,
        }
    }
    let t = layer.transform(outer.width.into(), outer.height.into())?;
    if [t.position.source, t.anchor_fraction.source, t.scale_percent.source, t.rotation_degrees.source]
        .iter()
        .any(|s| !matches!(s, craft_aep::ValueSource::Default | craft_aep::ValueSource::Stored))
    {
        return None;
    }
    let mut xy = t.position.value;
    for (i, name) in ["ADBE Position_0", "ADBE Position_1"].iter().enumerate() {
        match props.find(&["ADBE Transform Group", name]) {
            None => {}
            Some(PropNode::Property(pr)) if !pr.is_animated() && pr.expression_enabled() != Some(true) => {
                xy[i] = *pr.static_value()?.first()?;
            }
            _ => return None,
        }
    }
    let anchor = t.anchor_px(source.width.into(), source.height.into());
    Some([xy[0], xy[1], anchor[0], anchor[1], t.scale_percent.value[0], t.scale_percent.value[1], t.rotation_degrees.value])
}

fn rooted_x([base, slope]: [f64; 2], [change, rate]: [f64; 2], [start, speed]: [f64; 2], slider: f64) -> Option<[f64; 2]> {
    let velocity = slope + rate * slider;
    let result = [base + change * slider + velocity * start, velocity * speed];
    (slider.abs() <= 100_000. && result.iter().all(|v| v.abs() <= 1e6)).then_some(result)
}

fn static_angle(fallback: f64, scan: &super::literal::Inspection) -> Option<f64> {
    let a = scan.rotation.unwrap_or(fallback);
    (a.abs() <= 100_000. && scan.rotation_rate == 0. && scan.rotation_keys.iter().all(|(_, v)| *v == a)).then_some(a)
}

impl MotionTarget {
    /// Additional local X displacement relative to what the native reader
    /// already projected, expressed as offset + rate * root seconds.
    pub fn x_correction(&self, layer: &super::Layer, slider: f64) -> Option<[f64; 2]> {
        rooted_x(self.x_residual?, self.x_delta?, self.local_clock(layer)?, slider)
    }
    /// Angle already applied by parent::apply to descendant layers only.
    /// Directly painted layers can follow a different projection route.
    pub fn projected_parent_angle(&self) -> Option<f64> {
        self.parent_angle
    }
    /// Enclosing AV transforms only, ordered outermost first. Maps points
    /// by [a*x + c*y + e, b*x + d*y + f]. No target transform is included.
    pub fn to_root(&self, layer: &super::Layer) -> Option<[f64; 6]> {
        let mut result = [1., 0., 0., 1., 0., 0.];
        let mut cid = self.clocks.root;
        let spaces = layer.nested_spaces();
        if !spaces.is_empty() && spaces.len() != layer.nested_groups().len() {
            return None;
        }
        for (i, g) in layer.nested_groups().iter().take(self.depth(layer)?).enumerate() {
            if g.0 != cid {
                return None;
            }
            let &(child, pose) = self.clocks.spaces.get(&(g.0, g.1))?;
            let local = if let Some(space) = spaces.get(i) {
                let first = space.motion.first()?.1;
                if space.motion.iter().any(|v| v.1 != first) {
                    return None;
                }
                first
            } else {
                pose
            };
            result = concatenate(result, matrix(local)?)?;
            cid = child;
        }
        (cid == self.composition).then_some(result)
    }
    /// Outer group zero through to the leaf at nested_groups().len().
    pub fn depth(&self, layer: &super::Layer) -> Option<usize> {
        let mut path = layer
            .nested_groups()
            .iter()
            .map(|g| (g.0, g.1))
            .chain(std::iter::once((layer.composition, layer.id)))
            .enumerate()
            .filter(|(_, (c, id))| self.includes(*c, *id));
        let (depth, _) = path.next()?;
        path.next().is_none().then_some(depth)
    }
    pub fn is_direct(&self, layer: &super::Layer) -> bool {
        self.depth(layer).is_some_and(|d| layer.nested_groups().get(d).map_or(layer.id, |g| g.1) == self.layer)
    }
    /// Compose outer instance start times and positive stretches only.
    pub fn local_clock(&self, layer: &super::Layer) -> Option<[f64; 2]> {
        let (mut owner, mut offset, mut slope) = (self.clocks.root, 0., 1.);
        for g in layer.nested_groups().iter().take(self.depth(layer)?) {
            if g.0 != owner {
                return None;
            }
            let &(child, start, rate) = self.clocks.edges.get(&(g.0, g.1))?;
            (owner, offset, slope) = (child, (offset - start) * rate, slope * rate);
        }
        (owner == self.composition && offset.abs() < 100_000. && slope > 0. && slope < 100_000.).then_some([offset, slope])
    }
    fn includes(&self, composition: u32, id: u32) -> bool {
        self.composition == composition && (self.layer == id || self.descendants.contains(&id))
    }
    /// The property belongs to this instance, a same-comp parent of this
    /// instance or an enclosing composition layer. This says nothing about
    /// whether the expression's operation has been implemented.
    pub fn affects(&self, layer: &super::Layer) -> bool {
        self.includes(layer.composition, layer.id) || layer.nested_groups().iter().any(|g| self.includes(g.0, g.1))
    }
}

fn one<T>(mut iter: impl Iterator<Item = T>) -> Option<T> {
    let val = iter.next()?;
    iter.next().is_none().then_some(val)
}

fn parameter(path: &[u8]) -> Option<(usize, &'static str)> {
    if path.len() > 4096 {
        return None;
    }
    let parsed = crate::json::parse(path).ok()?;
    let map = parsed.as_object()?;
    let part = |k: &str| {
        let p = map.get(k)?;
        Some((p.get("matchName")?.as_str()?, p.get("index")?.as_u64()?))
    };
    if map.len() != 3 || part("0")? != ("ADBE Effect Parade", u32::MAX.into()) {
        return None;
    }
    let (name, slot) = part("1")?;
    if slot >= 128 {
        return None;
    }
    let kind = match (name, part("2")?) {
        ("ADBE Slider Control", ("ADBE Slider Control-0001", 1)) => "slider",
        ("ADBE Point Control", ("ADBE Point Control-0001", 1)) => "point",
        _ => return None,
    };
    Some((slot as usize, kind))
}

fn selector(row: Node<'_, '_>) -> Option<(u32, u32, usize, &'static str)> {
    if number(row, b"CprC")? != 1 {
        return None;
    }
    let p = one(row.children().filter(|n| n.is_list(b"CPrp")))?;
    let (slot, kind) = parameter(one(p.children().filter(|n| n.is(b"Utf8")))?.bytes()?)?;
    Some((number(p, b"CCId")?, number(p, b"CLId")?, slot, kind))
}

// In-memory layer identity, never serialized or carried into another parse.
fn key(l: craft_aep::Layer<'_, '_>) -> Option<usize> {
    Some(l.chunk().as_chunk()? as *const _ as usize)
}

fn sources<'f, 'a>(
    p: &craft_aep::Project<'f, 'a>,
    source: &crate::Template,
    root: Node<'f, 'a>,
    comps: &graph::Index<'f, 'a>,
) -> Option<(Vec<MotionLink>, HashMap<(usize, usize), usize>)> {
    let tag = [b"CIF3", b"CIF2", b"CIFO"].into_iter().find(|tag| root.child_list(tag).is_some())?;
    let panel = one(root.children().filter(|n| n.is_list(tag)))?;
    let mut lookup = HashMap::new();
    let mut sources = Vec::new();
    // A group may store additional strings. Only motion rows require a
    // single identifier field. Count the primary ID for uniqueness first.
    let mut seen = HashMap::new();
    let mut slots = HashMap::new();
    for (i, row) in panel.children().filter(|n| n.is_list(b"CCtl")).enumerate() {
        if i >= 512 {
            return None;
        }
        if let Some(id) = row.child(b"Utf8").and_then(|n| n.bytes()).filter(|s| !s.is_empty() && s.len() <= 1024) {
            *seen.entry(id).or_insert(0usize) += 1;
        }
        if let Some(target) = selector(row) {
            *slots.entry(target).or_insert(0usize) += 1;
        }
    }
    for row in panel.children().filter(|n| n.is_list(b"CCtl")) {
        let Some((cid, lid, slot, kind)) = selector(row) else { continue };
        let Some(id) = one(row.children().filter(|n| n.is(b"Utf8"))).and_then(|n| n.bytes()) else { continue };
        if seen.get(id) != Some(&1) || slots.get(&(cid, lid, slot, kind)) != Some(&1) {
            continue;
        }
        let Some(item) = one(source.items.iter().filter(|f| f.id.as_bytes() == id)) else { continue };
        if item.hidden || number(row, b"CTyp").map(i64::from) != Some(item.client_type) {
            continue;
        }
        if !matches!(
            (kind, &item.role),
            ("slider", Role::Editable { default: Value::Slider { .. }, .. })
                | ("point", Role::Unknown | Role::Editable { default: Value::Pair(_), .. })
        ) {
            continue;
        }
        let Some(comp) = comps.get(&cid) else { continue };
        let Some(owner) = one(comp.layers().filter(|l| l.header().is_some_and(|h| h.id == lid))) else { continue };
        let effects = owner.effects();
        let Some(fx) = effects.get(slot) else { continue };
        if !matches!((kind, fx.match_name()), ("slider", "ADBE Slider Control") | ("point", "ADBE Point Control")) {
            continue;
        }
        let Some(field) = one(p.effect_params(fx).into_iter().filter(|f| f.index == 1)) else { continue };
        if field.is_animated()
            || field.stored().is_some_and(|pr| pr.expression_enabled() == Some(true))
            || !matches!(
                (kind, field.match_name.as_str(), field.kind),
                ("point", "ADBE Point Control-0001", ParamKind::Point)
                    | ("slider", "ADBE Slider Control-0001", ParamKind::FloatSlider | ParamKind::FixedSlider | ParamKind::IntSlider)
            )
        {
            continue;
        }
        if lookup.insert((key(owner)?, slot), sources.len()).is_some() {
            return None;
        }
        sources.push(MotionLink { source_index: item.source_index, kind, slot, targets: Vec::new() });
    }
    Some((sources, lookup))
}

fn categories(s: &str) -> Vec<&'static str> {
    let mut out = Vec::new();
    for word in s.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        let tag = match word {
            "time" | "inPoint" | "outPoint" | "startTime" | "framesToTime" | "timeToFrames" => "time",
            "key" | "numKeys" | "nearestKey" | "marker" => "key",
            "ease" | "easeIn" | "easeOut" | "linear" => "interpolation",
            "degreesToRadians" | "radiansToDegrees" | "sin" | "cos" | "atan2" | "tan" => "angle",
            "valueAtTime" | "velocityAtTime" => "sample",
            "value" => "base",
            "sourceRectAtTime" | "width" | "height" => "bounds",
            "position" | "anchorPoint" | "scale" | "rotation" => "transform",
            "if" | "else" => "conditional",
            _ => continue,
        };
        if !out.contains(&tag) {
            out.push(tag);
        }
    }
    for (op, tag) in [('*', "product"), ('/', "quotient"), ('+', "sum"), ('-', "difference"), ('[', "indexOrVector"), ('?', "branch")] {
        if s.contains(op) {
            out.push(tag)
        }
    }
    out
}

fn formula(s: &str, channel: &str, kind: &str) -> &'static str {
    let code = s.trim_ascii().trim_end_matches(';').trim_ascii();
    let (v, code) = if let Some((decl, body)) = code.split_once([';', '\r', '\n'])
        && let Some((lhs, rhs)) = decl.split_once('=')
    {
        let lhs = lhs.trim_ascii();
        let id = ["var ", "const ", "let "].into_iter().find_map(|p| lhs.strip_prefix(p)).unwrap_or(lhs).trim_ascii();
        if id.is_empty()
            || !id.as_bytes()[0].is_ascii_alphabetic()
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || matches!(id, "time" | "value" | "effect")
            || rhs.trim_ascii() != "@"
        {
            return "other";
        }
        (id, body.trim_ascii())
    } else {
        ("@", code)
    };
    if code == v && matches!((channel, kind), ("position", "point") | ("rotation" | "time", "slider")) {
        return "direct";
    }
    if channel == "scale"
        && kind == "slider"
        && let Some(args) = code.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
        && let Some((x, y)) = args.split_once(',')
        && x.trim_ascii() == v
        && y.trim_ascii() == v
    {
        return "uniform";
    }
    if channel == "time"
        && kind == "slider"
        && let Some((x, y)) = code.split_once('*')
        && matches!((x.trim_ascii(),y.trim_ascii()),("time",r)|(r,"time") if r==v)
    {
        return "rate";
    }
    "other"
}

// Skip quoted material and comments. A reference embedded in an expression
// never promotes the surrounding operation to a supported formula.
fn resolve(s: &str, mut lookup: impl FnMut(controllers::Reference<'_>) -> Option<usize>) -> Option<(String, Vec<usize>)> {
    if s.len() > 4096 || s.contains(['@', '`']) {
        return None;
    }
    let expanded = controllers::expand_aliases(s)?;
    let mut src = expanded.as_str();
    let mut code = String::new();
    let mut uses = Vec::new();
    while !src.is_empty() {
        if let Some(rest) = src.strip_prefix("//") {
            src = &rest[rest.find(['\r', '\n']).unwrap_or(rest.len())..];
            code.push(' ');
            continue;
        }
        if let Some(rest) = src.strip_prefix("/*") {
            src = &rest[rest.find("*/")? + 2..];
            code.push(' ');
            continue;
        }
        if let Some(q @ ('\'' | '"')) = src.chars().next() {
            let (v, tail) = src[1..].split_once(q)?;
            if v.contains('\\') {
                return None;
            }
            src = tail;
            code.push('?');
            continue;
        }
        let is_ident = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '$');
        if src.starts_with(['e', 't', 'c'])
            && !code.trim_ascii_end().ends_with('.')
            && !code.ends_with(is_ident)
            && let Some((r, tail)) = controllers::reference(src)
            && !tail.starts_with(is_ident)
            && let Some(index) = lookup(r)
        {
            if !uses.contains(&index) {
                uses.push(index);
            }
            src = tail;
            code.push('@');
            continue;
        }
        let ch = src.chars().next()?;
        code.push(ch);
        src = &src[ch.len_utf8()..];
    }
    Some((code, uses))
}

fn collect(report: &crate::ReadReport) -> Option<Vec<MotionLink>> {
    let t = &report.template;
    let crate::Project::Aep { bytes, .. } = t.project.as_ref()? else { return None };
    if t.kind != crate::Kind::AfterEffects || t.items.len() > 512 || bytes.len() > 16 << 20 {
        return None;
    }
    let file = craft_aep::parse_with_limits(bytes, craft_aep::Limits { max_depth: 48, max_chunks: 100_000 }).ok()?;
    let p = craft_aep::Project::new(&file)?;
    let (root, comps) = graph::index(&p, t)?;
    let node = p.all_items().into_iter().find(|i| i.id() == Some(root) && i.comp().is_some())?.chunk();
    let (mut links, lookup) = sources(&p, t, node, &comps)?;
    if links.is_empty() {
        return Some(links);
    }
    let mut ids = comps.keys().copied().collect::<Vec<_>>();
    ids.sort_unstable();
    let mut clocks = Clocks { root, ..Clocks::default() };
    let sec = |v: craft_aep::Rational| (v.den > 0).then(|| v.num as f64 / v.den as f64);
    for (&cid, comp) in &comps {
        let Some(outer) = comp.header() else { continue };
        for l in comp.layers().take(128) {
            let Some(h) = l.header() else { continue };
            if h.layer_type != craft_aep::LayerType::Av {
                continue;
            }
            let Some(child) = h.source_id.and_then(|id| comps.get(&id).map(|c| (id, c))) else { continue };
            let Some(inner) = child.1.header() else { continue };
            if let Some(pose) = static_av(l, &outer, &inner) {
                clocks.spaces.insert((cid, h.id), (child.0, pose));
            }
            if h.stretch <= 0 || h.stretch_den == 0 || !super::formula::zero_clock(&outer) || !super::formula::zero_clock(&inner) {
                continue;
            }
            let Some(props) = l.properties() else { continue };
            match props.get("ADBE Time Remapping") {
                None => {}
                Some(PropNode::Property(pr))
                    if pr.flags() == Some(3)
                        && !pr.is_animated()
                        && pr.expression_enabled() != Some(true)
                        && pr.static_value().is_some_and(|v| v.as_slice() == [0.]) => {}
                _ => continue,
            }
            let Some(start) = sec(h.start) else { continue };
            clocks.edges.insert((cid, h.id), (child.0, start, f64::from(h.stretch_den) / f64::from(h.stretch)));
        }
    }
    let clocks = Arc::new(clocks);
    let mut layer_budget = 1024usize;
    let mut reads = 1024usize;
    let mut angle_budget = 64usize;
    let mut count = 0usize;
    'composition: for cid in ids {
        let c = comps.get(&cid)?;
        let Some(ch) = c.header() else { continue };
        let mut parents = HashMap::new();
        for l in c.layers() {
            layer_budget = layer_budget.checked_sub(1)?;
            let Some(h) = l.header() else { continue 'composition };
            if parents.len() >= 128 || parents.insert(h.id, h.parent_id).is_some() {
                continue 'composition;
            }
        }
        for l in c.layers() {
            let h = l.header()?;
            let Some(props) = l.properties() else { continue };
            for (key_name, channel) in [
                ("ADBE Scale", "scale"),
                ("ADBE Position", "position"),
                ("ADBE Rotate Z", "rotation"),
                ("ADBE Time Remapping", "time"),
                ("ADBE Anchor Point", "anchor"),
                ("ADBE Opacity", "opacity"),
                ("ADBE Position_0", "x"),
                ("ADBE Position_1", "y"),
            ] {
                let node = if channel == "time" { props.get(key_name) } else { props.find(&["ADBE Transform Group", key_name]) };
                let Some(PropNode::Property(pr)) = node else { continue };
                let Some(raw) = one(pr.chunk().children().filter(|n| n.is(b"Utf8"))).and_then(|v| v.bytes()).filter(|b| b.len() <= 4096) else {
                    continue;
                };
                if pr.expression_enabled() != Some(true) {
                    continue;
                }
                let Ok(expr) = std::str::from_utf8(raw) else { continue };
                let Some((code, uses)) = resolve(expr, |r| {
                    if reads == 0 {
                        return None;
                    }
                    reads -= 1;
                    let (owner, field, slot) = controllers::static_field(&p, l, r).ok()?;
                    if field.index != 1 {
                        return None;
                    }
                    lookup.get(&(key(owner)?, slot)).copied()
                }) else {
                    continue;
                };
                if reads == 0 {
                    return None;
                }
                for &index in &uses {
                    count += 1;
                    if count > 512 {
                        return None;
                    }
                    let link = links.get_mut(index)?;
                    let mut descendants = vec![];
                    if matches!(channel, "position" | "scale" | "rotation" | "anchor" | "x" | "y") {
                        for &candidate in parents.keys() {
                            let mut next = candidate;
                            for _ in 0..8 {
                                let Some(Some(pid)) = parents.get(&next) else { break };
                                if *pid == h.id {
                                    descendants.push(candidate);
                                    break;
                                }
                                next = *pid;
                            }
                        }
                    }
                    let single = uses.len() == 1 && !h.is_three_d();
                    let equation = if single && channel == "x" && link.kind == "slider" && super::formula::zero_clock(&ch) {
                        affine::parse(
                            &code,
                            [
                                h.in_point().and_then(sec).unwrap_or(f64::NAN),
                                h.out_point().and_then(sec).unwrap_or(f64::NAN),
                                sec(h.start).unwrap_or(f64::NAN),
                            ],
                        )
                    } else {
                        None
                    };
                    let x_delta = equation.map(affine::Equation::delta);
                    let operation = if x_delta.is_some() {
                        "affineX"
                    } else if single {
                        formula(&code, channel, link.kind)
                    } else {
                        "other"
                    };
                    let static_property = |name: &str| match props.find(&["ADBE Transform Group", name]) {
                        Some(PropNode::Property(pr)) => !pr.is_animated() && pr.expression_enabled() != Some(true),
                        None => true,
                        _ => false,
                    };
                    let tr = l.transform(ch.width.into(), ch.height.into());
                    use craft_aep::ValueSource::{Default, Stored};
                    // position_count skips expression followers. As long as
                    // the leader is static and has no expression, Position X
                    // was projected from that leader, not the follower.
                    let mut baseline = "none";
                    let x_residual = equation.and_then(|eq| {
                        baseline = "x_leader";
                        let t = tr.as_ref()?;
                        if pr.dims() != Some(1) || !static_property("ADBE Position") || !matches!(t.position.source, Default | Stored) {
                            return None;
                        }
                        baseline = "x_value";
                        let follower = if pr.is_animated() { None } else { pr.static_value().and_then(|v| v.first().copied()) };
                        let residual = eq.residual(t.position.value[0], follower)?;
                        baseline = "x_resolved";
                        Some(residual)
                    });
                    // Match the parent's own controller resolution exactly.
                    // Its rotation can already contain the published value,
                    // even when it differs from the stored Rotate Z.
                    let parent_angle =
                        if operation == "direct" && channel == "rotation" && !descendants.is_empty() && angle_budget > 0 && !pr.is_animated() {
                            angle_budget -= 1;
                            baseline = "angle_unknown";
                            tr.as_ref().and_then(|t| {
                                if !matches!(t.rotation_degrees.source, Default | Stored) {
                                    return None;
                                }
                                let mut scan = super::literal::parent(l, &ch, true).ok()?;
                                controllers::apply(&p, l, &ch, &mut scan, controllers::Scope::Parent);
                                let angle = static_angle(t.rotation_degrees.value, &scan)?;
                                baseline = if scan.rotation.is_some() { "angle_projected" } else { "angle_stored" };
                                Some(angle)
                            })
                        } else {
                            None
                        };
                    let scale = tr
                        .as_ref()
                        .filter(|t| {
                            static_property("ADBE Scale")
                                && matches!(t.scale_percent.source, craft_aep::ValueSource::Default | craft_aep::ValueSource::Stored)
                        })
                        .map(|t| [t.scale_percent.value[0], t.scale_percent.value[1]])
                        .filter(|s| s.iter().all(|n| n.abs() <= 1000.));
                    let origin = tr
                        .as_ref()
                        .filter(|_| ["ADBE Position", "ADBE Position_0", "ADBE Position_1"].into_iter().all(static_property))
                        .map(|t| [t.position.value[0], t.position.value[1]]);
                    let anchor = tr.as_ref().filter(|_| static_property("ADBE Anchor Point")).and_then(|t| {
                        let xy = match h.layer_type {
                            craft_aep::LayerType::Av => {
                                let (w, height) = p.layer_source_size(&l).filter(|&(w, h)| w > 0 && h > 0)?;
                                t.anchor_px(w.into(), height.into())
                            }
                            craft_aep::LayerType::Text | craft_aep::LayerType::Shape => t.text_anchor_px(),
                            _ => return None,
                        };
                        Some([xy[0], xy[1]])
                    });
                    link.targets.push(MotionTarget {
                        composition: cid,
                        layer: h.id,
                        root: cid == root,
                        channel,
                        formula: operation,
                        descendants,
                        parented: h.parent_id.is_some(),
                        parent: h.parent_id,
                        x_delta,
                        baseline,
                        x_residual,
                        parent_angle,
                        origin,
                        scale,
                        anchor,
                        clocks: clocks.clone(),
                        operators: categories(&code),
                    });
                }
            }
        }
    }
    Some(links)
}

/// Published sliders and points with unique, typed effect targets. Empty
/// results mean no recoverable link. This never evaluates expression code.
pub fn motion_links(report: &crate::ReadReport) -> Vec<MotionLink> {
    collect(report).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn separated_axis_counts_the_original_motion_once_in_a_stretched_instance() {
        // X = 20 + 3*t + (t-2)*slider. The leader contributes 125.
        // At root 10 and a 2 second start with half speed, local t=4.
        let evaluate = |v| rooted_x([-105., 3.], [-2., 1.], [-1., 0.5], v).map(|[b, r]| 125. + b + 10. * r);
        assert_eq!(evaluate(10.), Some(52.));
        assert_eq!(evaluate(12.), Some(56.));
        assert!(rooted_x([0., 0.], [0., 1.], [0., 1.], f64::NAN).is_none());
    }
    #[test]
    fn parent_angle_uses_projected_controller_only_for_a_constant_pose() {
        let mut scan = super::super::literal::Inspection::default();
        assert_eq!(static_angle(-30., &scan), Some(-30.));
        scan.rotation = Some(42.);
        scan.rotation_keys = vec![(0, 42.), (2, 42.)];
        assert_eq!(static_angle(-30., &scan), Some(42.));
        scan.rotation_keys.push((3, 43.));
        assert!(static_angle(-30., &scan).is_none());
    }
    #[test]
    fn enclosing_spaces_order_anchor_turn_and_nonuniform_scale() {
        let outer = matrix([30., 50., 2., 3., 200., 100., 90.]).unwrap();
        let inner = matrix([2., 3., 0., 0., 100., 100., 0.]).unwrap();
        let [a, b, c, d, e, f] = concatenate(outer, inner).unwrap();
        assert!((a * 3. + c * 7. + e - 23.).abs() < 1e-8);
        assert!((b * 3. + d * 7. + f - 56.).abs() < 1e-8);
        assert!(matrix([10., 5., 0., 0., 0., 100., 0.]).is_none());
    }
    #[test]
    fn motion_links_distinguish_identity_and_dependency() {
        let scan = |expr: &str, channel, kind| {
            let (code, uses) = resolve(expr, |_| Some(1))?;
            (!uses.is_empty()).then(|| formula(&code, channel, kind))
        };
        assert_eq!(scan("var n = thisComp.layer(1).effect(2)(1); [n, n];", "scale", "slider"), Some("uniform"));
        assert_eq!(scan("var n = thisComp.layer(1).effect(2)(1); [n, n+1];", "scale", "slider"), Some("other"));
        assert_eq!(scan("var owner=comp('C').layer('L'); owner.effect(1)(1)", "position", "point"), Some("direct"));
        assert_eq!(scan("comp('x').layer(2).effect(1)(1).value", "position", "point"), Some("direct"));
        assert_eq!(scan("time * effect(2)(1)", "time", "slider"), Some("rate"));
        assert_eq!(scan("time * effect(2)(1) / 10", "time", "slider"), Some("other"));
        assert_eq!(scan("value + effect(2)(1)", "position", "point"), Some("other"));
        assert_eq!(scan("other.effect(2)(1)", "position", "point"), None);
        assert_eq!(scan("'effect(2)(1)' + 1 // effect(2)(1)", "position", "point"), None);
        assert_eq!(scan("/*effect(2)(1)*/ value", "position", "point"), None);
        let (_, links) = resolve("comp('unpublished').layer(2).effect(1)(1)", |_| None).unwrap();
        assert!(links.is_empty());
    }
    #[test]
    fn instance_ids_need_the_owning_comp_for_direct_and_parent_targets() {
        let target = MotionTarget {
            composition: 101,
            layer: 234,
            channel: "position",
            formula: "direct",
            root: false,
            parented: false,
            parent: None,
            x_delta: None,
            baseline: "none",
            x_residual: None,
            parent_angle: None,
            origin: None,
            scale: None,
            anchor: None,
            clocks: Arc::default(),
            operators: vec![],
            descendants: vec![345],
        };
        assert!(target.includes(101, 234) && target.includes(101, 345));
        assert!(!target.includes(100, 234) && !target.includes(100, 345) && !target.includes(101, 346));
        let diagnostic = serde_json::to_value(target).unwrap();
        assert!(diagnostic.get("composition").is_none() && diagnostic.get("layer").is_none() && diagnostic.get("descendants").is_none());
    }
    #[test]
    fn motion_slot_is_zero_based_and_exact() {
        let s = r#"{"0":{"index":4294967295,"matchName":"ADBE Effect Parade"},"1":{"index":0,"matchName":"ADBE Slider Control"},"2":{"index":1,"matchName":"ADBE Slider Control-0001"}}"#;
        assert_eq!(parameter(s.as_bytes()), Some((0, "slider")));
        assert_eq!(parameter(s.replace("0001", "0002").as_bytes()), None);
        assert_eq!(parameter(s.replace("Slider Control-", "Point Control-").as_bytes()), None);
        assert_eq!(parameter(s.replace(":0,", ":128,").as_bytes()), None);
    }
}
