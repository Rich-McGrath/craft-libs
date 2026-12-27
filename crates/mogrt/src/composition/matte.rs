//! Project rectangular alpha track mattes into the receiving layer's
//! local space. Only partial text projection permits missing mattes.
use super::{Content, Layer, Reason, graph, layers, masks::Mask};
use craft_aep::{Comp, CompHeader, LayerType, MatteMode, Project, Rational, ValueSource};

#[derive(Default)]
struct Trace {
    rectangle_receiver: bool,
    depth: u8,
    stop: &'static str,
    details: Vec<&'static str>,
}
fn parent_hint(code: &str) -> &'static str {
    match code {
        "scale" => "matte_parent_scale",
        "position" => "matte_parent_position",
        "rotation" => "matte_parent_rotation",
        "anchor" => "matte_parent_anchor",
        "orientation" => "matte_parent_orientation",
        "unknown" => "matte_parent_extra_keys",
        "expr_layer" => "matte_parent_layer_ref",
        "expr_text" => "matte_parent_text",
        "expr_controller" => "matte_parent_controller",
        "expr_conditional" => "matte_parent_conditional",
        "expr_math" => "matte_parent_math",
        _ => "matte_parent_other",
    }
}

fn rectangle_midpoint(layer: &mut Layer, h: &CompHeader, resolved: bool) {
    if !layer.literal.fx_channels.contains("vector_rect_preview") {
        return;
    }
    let Some(mask) = layer.masks.first() else {
        return;
    };
    let at = (h.duration_units / 2) as i32;
    let Some(points) = super::masks::interpolate(&mask.keys, at, |a, b, u| a.iter().zip(b).map(|(a, b)| super::masks::mix(a, b, u)).collect()) else {
        return;
    };
    let [a, b, c, _] = points.as_slice() else {
        return;
    };
    let w = (b[0] - a[0]).hypot(b[1] - a[1]);
    let height = (c[0] - b[0]).hypot(c[1] - b[1]);
    let alpha = sample(&layer.opacities, layer.opacity, at, |a, b, u| a + (b - a) * u);
    let tag = if w.min(height) < 0.01 {
        "rect_mid_collapsed"
    } else if w.max(height) <= f64::from(h.width.min(h.height)) / 8. && w.min(height) >= w.max(height) * 0.9 {
        "rect_mid_small_square"
    } else if w.max(height) >= 4. * w.min(height) {
        "rect_mid_strip"
    } else {
        "rect_mid_plate"
    };
    let paint = match &layer.content {
        Content::Rectangle { fill, .. } if fill[3] > 0. => "rect_mid_fill",
        _ => "rect_mid_outline",
    };
    let tags = &mut layer.literal.fx_channels;
    tags.insert(tag);
    tags.insert(paint);
    tags.insert(if alpha <= 0. {
        "rect_mid_layer_hidden"
    } else if mask.sample_edges(at).0 <= 0. {
        "rect_mid_group_hidden"
    } else {
        "rect_mid_painted"
    });
    if !resolved {
        tags.insert(if paint == "rect_mid_fill" { "rect_retry_fill" } else { "rect_retry_outline" });
    }
}

// Midpoint diagnostic only. A bounding box intersection does not establish
// alpha coverage, particularly for paired mattes and hollow strokes.
fn retry_bounds(receiver: &Mask, plates: &[Mask], t: i32) -> Option<&'static str> {
    let bounds = |m: &Mask| {
        let path = super::masks::interpolate(&m.keys, t, |a, b, u| a.iter().zip(b).map(|(a, b)| super::masks::mix(a, b, u)).collect())?;
        let mut lo = [f64::INFINITY; 2];
        let mut hi = [f64::NEG_INFINITY; 2];
        for p in path {
            for i in 0..2 {
                for value in [p[i], p[i] + p[i + 2], p[i] + p[i + 4]] {
                    lo[i] = lo[i].min(value);
                    hi[i] = hi[i].max(value);
                }
            }
        }
        Some((lo, hi))
    };
    let (lo, hi) = bounds(receiver)?;
    if receiver.sample_edges(t).0 <= 0. || (0..2).any(|i| lo[i] >= hi[i]) {
        return Some("rect_retry_mid_empty");
    }
    let mut tag = "rect_retry_mid_hidden";
    for m in plates {
        if m.sample_edges(t).0 <= 0. {
            continue;
        }
        let (a, b) = bounds(m)?;
        if (0..2).all(|i| a[i].max(lo[i]) < b[i].min(hi[i])) {
            return Some("rect_retry_mid_bounds_overlap");
        }
        tag = "rect_retry_mid_bounds_disjoint";
    }
    Some(tag)
}

// A moving edge and point give a quadratic signed area. Its three
// Bernstein coefficients bound that area for the entire linear interval.
// Strictly convex quads overlap iff no edge of either separates them.
type Segment = [XY; 2];
fn overlaps(a: &[Segment; 4], b: &[Segment; 4]) -> bool {
    let cross = |x: XY, y: XY| x[0] * y[1] - x[1] * y[0];
    let delta = |x: XY, y: XY| [x[0] - y[0], x[1] - y[1]];
    let check = |p: &[Segment; 4], q: &[Segment; 4]| {
        let sign = cross(delta(p[1][0], p[0][0]), delta(p[2][0], p[0][0])).signum();
        (0..4).all(|i| {
            let u = p[i];
            let v = p[(i + 1) % 4];
            let x = delta(v[0], u[0]);
            let y = delta(v[1], u[1]);
            let inside = |w: &Segment| {
                let s = delta(w[0], u[0]);
                let t = delta(w[1], u[1]);
                sign * cross(x, s) > 1e-8 && sign * cross(y, t) > 1e-8 && sign * (cross(x, t) + cross(y, s)) > 2e-8
            };
            inside(&p[(i + 2) % 4]) && q.iter().any(inside)
        })
    };
    check(a, b) && check(b, a)
}

pub(super) fn continuous_subtraction(masks: &[Mask]) -> bool {
    let Some((receiver, plates)) = masks.split_first() else { return false };
    if !(1..=15).contains(&plates.len()) || receiver.mode != "add" || plates.iter().any(|m| m.mode != "subtract") {
        return false;
    }
    let mut ticks = vec![];
    for m in masks {
        if m.inverted
            || m.keys.is_empty()
            || m.expansion != 0.
            || m.feather != 0.
            || m.edges.iter().any(|k| k.1[1..] != [0.; 2])
            || m.keys.iter().any(|k| k.1.len() != 4 || k.1.iter().any(|v| v[2..] != [0.; 4]))
        {
            return false;
        }
        ticks.extend(m.keys.iter().map(|k| k.0).chain(m.edges.iter().map(|k| k.0)));
    }
    ticks.sort_unstable();
    ticks.dedup();
    if ticks.len() > 2048 {
        return false;
    }
    if ticks.len() == 1 {
        ticks.push(ticks[0]);
    }
    let mut verified = false;
    for t in ticks.windows(2) {
        let live = |m: &Mask| t.iter().any(|&time| m.sample_edges(time).0 > 0.);
        if !live(receiver) || !plates.iter().any(live) {
            continue;
        }
        let segment = |m: &Mask| {
            let at = |time| super::masks::interpolate(&m.keys, time, |a, b, u| a.iter().zip(b).map(|(a, b)| super::masks::mix(a, b, u)).collect());
            let a = at(t[0])?;
            let b = at(t[1])?;
            Some(std::array::from_fn::<_, 4, _>(|i| [[a[i][0], a[i][1]], [b[i][0], b[i][1]]]))
        };
        let Some(r) = segment(receiver) else { return false };
        if !plates.iter().any(|p| live(p) && segment(p).is_some_and(|q| overlaps(&r, &q))) {
            return false;
        }
        verified = true;
    }
    verified
}

// A sibling outside the receiver must not disqualify every other plate.
// Keep the stored alpha clock. Change a point sample only when both
// adjacent intervals (including joins back to stored space) remain covered.
fn recover_plate(receiver: &Mask, stored: &mut Mask, evaluated: &Mask) -> &'static str {
    if receiver.mode != "add"
        || stored.mode != "subtract"
        || evaluated.mode != "subtract"
        || [receiver, &*stored, evaluated].iter().any(|m| {
            m.inverted
                || m.keys.is_empty()
                || m.feather != 0.
                || m.expansion != 0.
                || m.edges.iter().any(|k| k.1[1..] != [0.; 2])
                || m.keys.iter().any(|k| k.1.len() != 4 || k.1.iter().any(|v| v[2..] != [0.; 4]))
        })
    {
        return "matte_retry_topology";
    }
    let mut times = vec![];
    for m in [receiver, &*stored, evaluated] {
        times.extend(m.keys.iter().map(|k| k.0).chain(m.edges.iter().map(|k| k.0)));
    }
    times.sort_unstable();
    times.dedup();
    if !(2..=512).contains(&times.len()) {
        return "matte_retry_clock";
    }
    let path = |m: &Mask, t| {
        super::masks::interpolate(&m.keys, t, |a, b, u| a.iter().zip(b).map(|(a, b)| super::masks::mix(a, b, u)).collect()).unwrap_or_default()
    };
    let mut current = Vec::with_capacity(times.len());
    let mut target = Vec::with_capacity(times.len());
    let mut next = Vec::with_capacity(times.len());
    let mut edges = Vec::with_capacity(times.len());
    let mut active = Vec::with_capacity(times.len());
    for &t in &times {
        let alpha = stored.sample_edges(t).0;
        if (alpha - evaluated.sample_edges(t).0).abs() > 1e-6 {
            return "matte_retry_alpha";
        }
        active.push(alpha > 0. && receiver.sample_edges(t).0 > 0.);
        edges.push((t, [alpha, 0., 0.]));
        current.push((t, path(stored, t)));
        target.push(path(receiver, t));
        next.push(path(evaluated, t));
    }
    let join = |a: &[[f64; 6]], b: &[[f64; 6]]| std::array::from_fn::<_, 4, _>(|i| [[a[i][0], a[i][1]], [b[i][0], b[i][1]]]);
    let mut rebased = false;
    for pass in 0..2 {
        if pass == 1 {
            // One fixed change of basis for the whole animation. Match the
            // first active, noncollapsed stored footprint inside the receiver.
            // Never recenter subsequent frames, which would erase motion.
            let span = |v: &[[f64; 6]], axis: usize| {
                let lo = v.iter().map(|p| p[axis]).fold(f64::INFINITY, f64::min);
                let hi = v.iter().map(|p| p[axis]).fold(f64::NEG_INFINITY, f64::max);
                ((lo + hi) * 0.5, hi - lo)
            };
            let mut reason = "matte_rebase_no_reference";
            let reference = (0..times.len()).find_map(|i| {
                let old = &current[i].1;
                let new = &next[i];
                if !active[i] || !overlaps(&join(old, old), &join(&target[i], &target[i])) {
                    return None;
                }
                let mut basis = [[0.; 3]; 2];
                for (k, b) in basis.iter_mut().enumerate() {
                    let (c, w) = span(old, k);
                    let (d, h) = span(new, k);
                    if w < 0.01 || h < 0.01 || !(1. / 64.0..=64.).contains(&(w / h)) {
                        reason = "matte_rebase_extent";
                        return None;
                    }
                    *b = [c, d, w / h];
                }
                Some(basis)
            });
            let Some(basis) = reference else {
                return reason;
            };
            for v in next.iter_mut().flatten() {
                for (k, [to, from, scale]) in basis.into_iter().enumerate() {
                    v[k] = to + (v[k] - from) * scale;
                    if !v[k].is_finite() || v[k].abs() > 100_000. {
                        return "matte_rebase_range";
                    }
                }
            }
            rebased = true;
        }
        let mut changed = false;
        let mut eligible = false;
        for i in 0..times.len() {
            if !active[i] || !current[i].1.iter().flatten().zip(next[i].iter().flatten()).any(|(x, y)| (x - y).abs() > 0.001) {
                continue;
            }
            eligible = true;
            let safe = |j: usize| {
                let proposed = join(&next[i], &current[j].1);
                overlaps(&join(&target[i], &target[j]), &proposed) && overlaps(&join(&current[i].1, &current[j].1), &proposed)
            };
            if (i == 0 || safe(i - 1)) && (i + 1 == times.len() || safe(i + 1)) {
                current[i].1.clone_from(&next[i]);
                changed = true;
            }
        }
        if changed {
            super::graph::timing::compact_motion(&mut current, &mut edges);
            stored.keys = current;
            stored.edges = edges;
            return if rebased { "matte_rebase_estimated" } else { "matte_retry_motion_recovered" };
        }
        if !eligible {
            return if rebased { "matte_rebase_static" } else { "matte_retry_no_active_delta" };
        }
    }
    "matte_rebase_disjoint"
}

pub(super) fn apply<'f, 'a>(
    p: &Project<'f, 'a>,
    comp: &Comp<'f, 'a>,
    layer: craft_aep::Layer<'f, 'a>,
    h: &CompHeader,
    duration: Rational,
    out: &mut [Layer],
    resolve_matte: bool,
) -> Result<(), Reason> {
    let matte = layer.track_matte().ok_or(Reason::Matte)?;
    let mut previous = None;
    let mut selected = None;
    let id = layer.header().ok_or(Reason::LayerHeader)?.id;
    for candidate in comp.layers().take(128) {
        let k = candidate.header().ok_or(Reason::LayerHeader)?.id;
        if k == id && matte.layer.is_none() {
            selected = previous;
            break;
        }
        if matte.layer == Some(k) && k != id {
            selected = Some(candidate);
        }
        previous = Some(candidate);
    }
    let rectangle_receiver = resolve_matte
        && matte.mode == MatteMode::AlphaInverted
        && !out.is_empty()
        && out.iter().all(|l| l.literal.fx_channels.contains("vector_rect_preview"));
    let mut trace = Trace { rectangle_receiver, stop: "missing_source", ..Default::default() };
    let mut rect = selected.and_then(|v| Rectangle::read(p, comp, v, h, duration, matte.mode, (true, &mut trace)));
    let retry =
        !resolve_matte && matte.mode == MatteMode::AlphaInverted && out.iter().any(|l| l.literal.fx_channels.contains("vector_rect_measured"));
    let mut candidate = if retry {
        let mut trace = Trace { rectangle_receiver: true, ..Default::default() };
        selected.and_then(|v| Rectangle::read(p, comp, v, h, duration, matte.mode, (true, &mut trace)))
    } else {
        None
    };
    let omissions = if let Some(r) = &rect {
        let mut tags = r.omitted.clone();
        tags.push("matte_projection");
        tags
    } else {
        let mut tags = describe(p, selected, h, matte.mode, true);
        for category in trace.details.into_iter().chain([trace.stop]) {
            if !tags.contains(&category) {
                tags.push(category);
            }
        }
        tags
    };
    for l in out {
        rectangle_midpoint(l, h, resolve_matte);
        let projected = rect.as_mut().and_then(|r| {
            if r.omitted.contains(&"matte_nested_ink_bounds") && (!r.inverted || !l.literal.fx_channels.contains("vector_rect_preview")) {
                l.matte_loss.insert(0, if !r.inverted { "alpha_ink_mode" } else { "alpha_ink_receiver" });
                return None;
            }
            r.project_all(l, h, duration)
        });
        let static_effect = rect.as_ref().zip(projected.as_deref()).is_some_and(|(r, masks)| r.unresolved_static_effect(masks));
        if let Some(mut masks) = projected.filter(|_| !static_effect) {
            if !resolve_matte
                && l.literal.fx_channels.contains("vector_rect_approximate")
                && let Some(receiver) = l.masks.first()
                && let Some(tag) = retry_bounds(receiver, &masks, (h.duration_units / 2) as i32)
            {
                l.literal.fx_channels.insert(tag);
            }
            if retry
                && l.literal.fx_channels.contains("vector_rect_measured")
                && let Some(receiver) = l.masks.first()
            {
                if let Some(projected) = candidate
                    .as_mut()
                    .filter(|r| r.omitted.contains(&"matte_geometry_projected") && !r.omitted.contains(&"matte_nested_ink_bounds"))
                    .and_then(|r| r.project_all(l, h, duration))
                    .filter(|v| v.len() == masks.len())
                {
                    let mut cost: usize = masks.iter().map(|m| m.keys.len() * m.keys[0].1.len()).sum();
                    let mut estimated = false;
                    for (m, other) in masks.iter_mut().zip(projected) {
                        let mut updated = m.clone();
                        let tag = recover_plate(receiver, &mut updated, &other);
                        let proposed = cost - m.keys.len() * m.keys[0].1.len() + updated.keys.len() * updated.keys[0].1.len();
                        if proposed <= 8192 {
                            cost = proposed;
                            estimated |= tag == "matte_rebase_estimated";
                            *m = updated;
                            l.literal.fx_channels.insert(tag);
                        } else {
                            l.literal.fx_channels.insert("matte_retry_budget");
                        }
                    }
                    if estimated && l.masks.len() == 1 {
                        l.literal.rebased_inner = masks.len();
                    }
                } else {
                    l.literal.fx_channels.insert("matte_retry_no_projection");
                }
            }
            l.masks.extend(masks);
            if let Some(r) = rect.as_ref() {
                for &reason in &r.omitted {
                    l.literal.skipped_animation = true;
                    if !l.matte_loss.contains(&reason) {
                        l.matte_loss.push(reason);
                    }
                }
            }
        } else {
            l.literal.skipped_matte = true;
            for &category in &omissions {
                if !l.matte_loss.contains(&category) {
                    l.matte_loss.push(category);
                }
            }
            if let Some(r) = &rect {
                let category = if static_effect { "matte_static_effect" } else { r.projection_limit(l).unwrap_or("matte_sampling") };
                if let Some(tag) = r.failure
                    && !l.matte_loss.contains(&tag)
                {
                    l.matte_loss.push(tag);
                }
                if !l.matte_loss.contains(&category) {
                    l.matte_loss.push(category);
                }
            }
        }
    }
    Ok(())
}

// Stable categories only. Do not publish source strings or controller labels.
pub(super) fn effect_channels<'f, 'a>(p: &Project<'f, 'a>, l: craft_aep::Layer<'f, 'a>, matte: bool) -> std::collections::BTreeSet<&'static str> {
    let mut out = std::collections::BTreeSet::new();
    if !active_effects(l) {
        return out;
    }
    for fx in l.effects().iter().filter(|fx| fx.enabled() != Some(false)).take(64) {
        let names = match fx.match_name() {
            "ADBE Geometry2" | "ADBE Geometry" => ["transform_keys", "matte_transform_keys", "transform_formula", "matte_transform_formula"],
            "ADBE Slider Control" | "ADBE Checkbox Control" | "ADBE Point Control" | "ADBE Angle Control" => {
                ["control_keys", "matte_control_keys", "control_formula", "matte_control_formula"]
            }
            "ADBE Linear Wipe" | "ADBE Radial Wipe" => ["wipe_keys", "matte_wipe_keys", "wipe_formula", "matte_wipe_formula"],
            "ADBE Gaussian Blur 2" | "ADBE Motion Blur" | "ADBE Fast Blur" | "ADBE Motion Blur 2" => {
                ["blur_keys", "matte_blur_keys", "blur_formula", "matte_blur_formula"]
            }
            "ADBE Fill" | "ADBE Tint" | "ADBE Color Control" | "ADBE Ramp" => {
                ["color_keys", "matte_color_keys", "color_formula", "matte_color_formula"]
            }
            "ADBE Offset" | "ADBE Tile" | "ADBE Transform" | "ADBE Mirror" => {
                ["offset_keys", "matte_offset_keys", "offset_formula", "matte_offset_formula"]
            }
            "ADBE Displacement Map" | "ADBE Turbulent Displace" | "ADBE Wave Warp" => {
                ["warp_keys", "matte_warp_keys", "warp_formula", "matte_warp_formula"]
            }
            "ADBE Drop Shadow" | "ADBE Glow" | "ADBE Glo2" => ["light_keys", "matte_light_keys", "light_formula", "matte_light_formula"],
            _ => ["other_effect_keys", "matte_other_effect_keys", "other_effect_formula", "matte_other_effect_formula"],
        };
        for param in p.effect_params(fx).into_iter().take(128) {
            if param.is_animated() {
                out.insert(names[usize::from(matte)]);
            }
            if param.stored().is_some_and(|v| v.expression_enabled() == Some(true)) {
                out.insert(names[2 + usize::from(matte)]);
            }
        }
    }
    out
}
// Fill only changes RGB when its mask/invert options are at their
// defaults and the blend has a validated constant value.
fn alpha_preserving_fill(params: &[craft_aep::EffectParam<'_, '_>]) -> bool {
    use craft_aep::{ParamKind, ParamValue};
    params.iter().filter(|v| v.kind == ParamKind::Color).count() == 1
        && params.iter().any(|v| v.name == "Opacity" && v.kind == ParamKind::FixedSlider)
        && params.iter().all(|v| {
            v.index == 0
                || v.kind == ParamKind::Color
                || (!v.is_animated()
                    && !v.stored().is_some_and(|p| p.expression_enabled() == Some(true))
                    && if v.name == "Opacity" {
                        matches!(v.value(),Some(ParamValue::Number(n)) if (0.0..=1.).contains(&n))
                    } else {
                        v.is_default() == Some(true)
                    })
        })
}
fn active_effects(layer: craft_aep::Layer<'_, '_>) -> bool {
    layer.header().is_none_or(|h| h.is_effects_enabled()) && layer.effects().iter().any(|fx| fx.enabled() != Some(false))
}

#[derive(Default, Clone)]
struct PlateMotion {
    path: Vec<craft_aep::PathVertex>,
    outline: Option<f64>,
    // Before the layer anchor is applied, the rectangle's own offset
    // is in the group's coordinate system. It is not part of the pivot.
    local_position: XY,
    transform: Option<PlateTransform>,
    opacity: Vec<(i32, f64)>,
    fill_opacity: Vec<(i32, f64)>,
    sizes: super::formula::Motion,
    group: super::formula::Motion,
    offset: super::formula::Motion,
}

#[derive(Clone, Default)]
struct PlateTransform {
    anchor: super::formula::Motion,
    scale: super::formula::Motion,
    rotation: f64,
}

impl PlateMotion {
    // The measured ink box already includes the first anchor. Subtract
    // subsequent anchor motion in baseline pixels, before layer scaling.
    fn ink_anchor(track: &[(i32, XY)]) -> Option<(XY, Option<Self>)> {
        if !valid_matte_position(track) {
            return None;
        }
        let first = track[0].1;
        let motion = track
            .iter()
            .any(|(_, p)| *p != first)
            .then(|| Self { offset: track.iter().map(|&(t, [x, y])| (t, [first[0] - x, first[1] - y])).collect(), ..Default::default() });
        Some((first, motion))
    }
    fn transform_point(&self, point: XY, center: XY, t: i32) -> XY {
        let Some(tr) = &self.transform else { return point };
        let delta = sample(&self.group, [0.; 2], t, pair);
        let anchor = sample(&tr.anchor, [0.; 2], t, pair);
        let scale = sample(&tr.scale, [100.; 2], t, pair);
        let pivot: XY = std::array::from_fn(|i| center[i] - self.local_position[i] + delta[i]);
        let local = std::array::from_fn(|i| (point[i] - pivot[i] - anchor[i]) * scale[i] / 100.);
        let rotated = turn(local, tr.rotation);
        std::array::from_fn(|i| pivot[i] + rotated[i])
    }
}

fn plate_transform<'f, 'a>(
    h: &CompHeader,
    delay: i32,
    group: craft_aep::PropGroup<'f, 'a>,
    context: Option<(&Project<'f, 'a>, craft_aep::Layer<'f, 'a>)>,
) -> Result<Option<PlateTransform>, &'static str> {
    use craft_aep::PropNode;
    let vector = |name, limit: f64, reason| -> Result<super::formula::Motion, &'static str> {
        let Some(node) = group.get(name) else { return Ok(vec![]) };
        let PropNode::Property(prop) = node else { return Err(reason) };
        if !matches!(prop.dims(), Some(2 | 3)) {
            return Err(reason);
        }
        let xy = |v: &[f64]| Some([*v.first()?, *v.get(1)?]);
        let mut keys = if prop.is_animated() {
            if prop.time_scale() != Some(h.time_base.timescale) {
                return Err(reason);
            }
            let mut values = super::curves::keys(prop, xy).ok_or(reason)?;
            for (t, _) in &mut values {
                *t = t.checked_add(delay).ok_or(reason)?;
            }
            values
        } else {
            vec![]
        };
        let base = if prop.is_animated() { keys.first().ok_or(reason)?.1 } else { prop.static_value().and_then(|v| xy(&v)).ok_or(reason)? };
        if prop.expression_enabled() == Some(true) {
            let (project, layer) = context.ok_or(reason)?;
            keys = resolved_geometry(project, layer, h, prop, base, delay, &keys)?;
        } else if keys.is_empty() {
            keys.push((0, base));
        }
        if !valid_matte_position(&keys) || keys.iter().any(|(_, v)| v.iter().any(|n| n.abs() > limit)) {
            return Err(reason);
        }
        Ok(keys)
    };
    let fixed = |name| -> Option<f64> {
        match group.get(name) {
            None => Some(0.),
            Some(PropNode::Property(v)) if !v.is_animated() && v.expression_enabled() != Some(true) => {
                v.static_value()?.first().copied().filter(|n| n.abs() <= 100_000.)
            }
            _ => None,
        }
    };
    if fixed("ADBE Vector Skew") != Some(0.) {
        return Err("matte_group_skew_blocked");
    }
    let rotation = fixed("ADBE Vector Rotation").ok_or("matte_group_rotation_blocked")?;
    let scale = vector("ADBE Vector Scale", 1000., "matte_group_scale_blocked")?;
    let anchor = vector("ADBE Vector Anchor", 100_000., "matte_group_anchor_blocked")?;
    if rotation == 0. && scale.iter().all(|k| k.1 == [100.; 2]) && anchor.iter().all(|k| k.1 == [0.; 2]) {
        return Ok(None);
    }
    Ok(Some(PlateTransform { anchor, scale, rotation }))
}
fn resolved_geometry<'f, 'a>(
    p: &Project<'f, 'a>,
    l: craft_aep::Layer<'f, 'a>,
    h: &CompHeader,
    prop: craft_aep::Property<'f, 'a>,
    base: XY,
    delay: i32,
    keys: &[(i32, XY)],
) -> Result<super::formula::Motion, &'static str> {
    if !matches!(prop.dims(), Some(2 | 3)) {
        return Err("matte_geometry_dimensions");
    }
    if let Some(track) = super::controllers::shape_vector(p, l, h, prop, base, delay, keys) {
        return Ok(track);
    }
    super::controllers::vector_expr::rectangle_formula(p, l, h, prop, base, keys)
}

// Resolve the pivot with its own rectangle as a unit. Never change the
// stored mask if any participating dimension or transform is unknown.
fn resolve_plate<'f, 'a>(
    (p, l, h, delay): (&Project<'f, 'a>, craft_aep::Layer<'f, 'a>, &CompHeader, i32),
    group: craft_aep::PropGroup<'f, 'a>,
    rect: craft_aep::PropGroup<'f, 'a>,
    [origin, size, offset]: [XY; 3],
    motion: &PlateMotion,
) -> Result<PlateMotion, &'static str> {
    let mut result = motion.clone();
    result.transform = plate_transform(h, delay, group, Some((p, l)))?;
    for (node, base, curve, bounds) in [
        (group.get("ADBE Vector Position"), origin, &mut result.group, false),
        (rect.get("ADBE Vector Rect Size"), size, &mut result.sizes, true),
        (rect.get("ADBE Vector Rect Position"), offset, &mut result.offset, false),
    ] {
        let Some(craft_aep::PropNode::Property(prop)) = node else { continue };
        if prop.expression_enabled() != Some(true) {
            continue;
        }
        let mut input = if prop.is_animated() {
            if prop.time_scale() != Some(h.time_base.timescale) {
                return Err("matte_geometry_time");
            }
            super::curves::keys(prop, |v| Some([*v.first()?, *v.get(1)?])).ok_or("matte_geometry_keys")?
        } else {
            vec![]
        };
        for (t, _) in &mut input {
            *t = t.checked_add(delay).ok_or("matte_geometry_time")?;
        }
        let mut track = resolved_geometry(p, l, h, prop, base, delay, &input)?;
        if !valid_matte_position(&track) {
            return Err("matte_geometry_range");
        }
        for (_, xy) in &mut track {
            if bounds {
                if xy.iter().any(|v| !(0.0..=16384.).contains(v)) {
                    return Err("matte_geometry_size");
                }
            } else {
                *xy = [xy[0] - base[0], xy[1] - base[1]];
            }
        }
        *curve = track;
    }
    Ok(result)
}
fn vector_curve<'f, 'a>(
    node: Option<craft_aep::PropNode<'f, 'a>>,
    base: XY,
    (project, l): (&Project<'f, 'a>, craft_aep::Layer<'f, 'a>),
    h: &CompHeader,
    delay: i32,
    omitted: &mut Vec<&'static str>,
    label: &'static str,
) -> Option<super::formula::Motion> {
    use super::formula;
    let Some(node) = node else { return Some(vec![]) };
    let craft_aep::PropNode::Property(p) = node else { return None };
    let mut keys = Vec::new();
    if p.is_animated() {
        if p.time_scale() != Some(h.time_base.timescale) {
            return None;
        }
        keys = super::curves::keys(p, |v| Some([*v.first()?, *v.get(1)?]))?;
        for (t, _) in &mut keys {
            *t = t.checked_add(delay)?;
        }
    }
    if p.expression_enabled() == Some(true) {
        let raw = p.chunk().child(b"Utf8")?.bytes()?;
        let parsed = formula::body(raw).and_then(|body| {
            if body == "value" {
                return Some(keys.clone());
            }
            if p.is_animated() && body.contains("value") {
                return None;
            }
            let normalized = formula::clock_symbols(body, &l.header()?, h)?;
            formula::position(&normalized, base, h)
        });
        if let Some(result) = parsed
            .or_else(|| super::controllers::vector_source(project, l, h, p, base, true))
            .or_else(|| super::controllers::shape_vector(project, l, h, p, base, delay, &keys))
        {
            keys = result
        } else {
            if raw.len() > 65536 {
                return None;
            }
            let hints = super::literal::expression_categories(std::str::from_utf8(raw).ok()?);
            for tag in ["approximate_matte_bounds", label].into_iter().chain(hints) {
                if !omitted.contains(&tag) {
                    omitted.push(tag);
                }
            }
        }
    }
    if keys.len() > 512 || keys.iter().any(|(_, xy)| xy.iter().any(|v| v.abs() > 100_000. || !v.is_finite())) {
        return None;
    }
    if label != "size_expression" {
        for (_, xy) in &mut keys {
            xy[0] -= base[0];
            xy[1] -= base[1];
        }
    } else if keys.iter().any(|(_, xy)| xy.iter().any(|v| !(0.0..=16384.).contains(v))) {
        return None;
    }
    Some(keys)
}

// Preserve known offsets and stored bounds. Additional group properties
// are flagged as approximate rather than interpreted as a transform.
fn plates<'f, 'a>(
    project: &Project<'f, 'a>,
    l: craft_aep::Layer<'f, 'a>,
    h: &CompHeader,
    (delay, stage, rectangle_receiver): (i32, &mut &'static str, bool),
    motions: &mut Vec<PlateMotion>,
    additional: &mut Vec<(XY, XY)>,
    omitted: &mut Vec<&'static str>,
) -> Option<(XY, XY, f32)> {
    use craft_aep::PropNode;
    *stage = "plate_root";
    let PropNode::Group(root) = l.properties()?.get("ADBE Root Vectors Group")? else { return None };
    let entries = root.entries();
    let groups = l.shape_groups();
    *stage = "plate_group_count";
    if !(1..=16).contains(&groups.len()) || entries.len() != groups.len() {
        return None;
    }
    let mut first = None;
    for (group, g) in entries.iter().zip(&groups) {
        *stage = "plate_group_structure";
        let mut shape = g.clone();
        let mut motion = PlateMotion::default();
        if group.match_name != "ADBE Vector Group" {
            return None;
        }
        let PropNode::Group(v) = &group.node else { return None };
        if let Some(transform) = v.get("ADBE Vector Transform Group") {
            let PropNode::Group(transform) = transform else { return None };
            *stage = "plate_group_position";
            motion.group =
                vector_curve(transform.get("ADBE Vector Position"), shape.position.value, (project, l), h, delay, omitted, "group_expression")?;
            if shape.position.source == ValueSource::Keyframed && !motion.group.is_empty() {
                shape.position.source = ValueSource::Stored;
            }
            // Translation and alpha are sampled separately. An expression
            // on either must not discard a stored pivot, rotation or scale.
            if !transform.entries().iter().any(|e| {
                !matches!(e.match_name.as_str(), "ADBE Vector Position" | "ADBE Vector Group Opacity")
                    && matches!(e.node,PropNode::Property(p) if p.expression_enabled()==Some(true))
            }) {
                match plate_transform(h, delay, transform, None) {
                    Ok(Some(tr)) => {
                        if !omitted.contains(&"matte_group_transform_projected") {
                            omitted.push("matte_group_transform_projected");
                        }
                        motion.transform = Some(tr);
                    }
                    Ok(None) => (),
                    Err(tag) => {
                        if !omitted.contains(&tag) {
                            omitted.push(tag);
                        }
                    }
                }
            }
            if let Some(PropNode::Property(prop)) = transform.get("ADBE Vector Group Opacity") {
                if let Some(track) = super::controllers::matte_paint_opacity(project, l, h, prop, delay, omitted) {
                    if track.iter().any(|k| k.1 < 1.) && !omitted.contains(&"matte_group_alpha_projected") {
                        omitted.push("matte_group_alpha_projected");
                    }
                    motion.opacity = track;
                } else if !omitted.contains(&"group_opacity_unresolved") {
                    omitted.push("group_opacity_unresolved");
                }
            }
            for e in transform.entries() {
                if let PropNode::Property(prop) = e.node
                    && (prop.is_animated() || prop.expression_enabled() == Some(true))
                {
                    let tag = match e.match_name.as_str() {
                        "ADBE Vector Scale" | "ADBE Vector Anchor" if motion.transform.is_some() => continue,
                        "ADBE Vector Scale" => "group_scale_motion",
                        "ADBE Vector Anchor" => "group_anchor_motion",
                        "ADBE Vector Rotation" => "group_rotation_motion",
                        "ADBE Vector Group Opacity" => "group_opacity_motion",
                        "ADBE Vector Position" => continue,
                        _ => "group_other_motion",
                    };
                    if !omitted.contains(&tag) {
                        omitted.push(tag);
                    }
                }
            }
            if transform.entries().iter().any(|e| match e.match_name.as_str() {
                "ADBE Vector Position" => false,
                "ADBE Vector Scale" | "ADBE Vector Anchor" | "ADBE Vector Rotation" if motion.transform.is_some() => false,
                "ADBE Vector Group Opacity" => motion.opacity.is_empty(),
                _ => true,
            }) {
                for tag in ["approximate_matte_bounds", "group_transform"] {
                    if !omitted.contains(&tag) {
                        omitted.push(tag);
                    }
                }
            }
        }
        *stage = "plate_contents";
        let PropNode::Group(contents) = v.get("ADBE Vectors Group")? else { return None };
        if let Some(node) = contents.find(&["ADBE Vector Graphic - Fill", "ADBE Vector Fill Opacity"]) {
            *stage = "matte_fill_opacity_unresolved";
            let PropNode::Property(prop) = node else { return None };
            motion.fill_opacity = super::controllers::matte_paint_opacity(project, l, h, prop, delay, omitted)?;
            if motion.fill_opacity.iter().any(|k| k.1 < 1.) && !omitted.contains(&"matte_fill_alpha_projected") {
                omitted.push("matte_fill_alpha_projected");
            }
        }
        // One closed, filled path can be projected directly. Its handles
        // are absolute layer points until the receiver transform is applied.
        if groups.len() == 1 && shape.items.iter().any(|i| matches!(i, craft_aep::ShapeItem::Path { .. })) {
            use craft_aep::ShapeItem;
            *stage = "plate_bezier";
            let mut alpha = None;
            for item in &shape.items {
                match item {
                    ShapeItem::Path { paths, .. } if motion.path.is_empty() => {
                        let [s] = paths.as_slice() else { return None };
                        if s.open || s.closed_flag != 1 || !(2..=512).contains(&s.vertex_count()) || !s.points.len().is_multiple_of(3) {
                            return None;
                        }
                        motion.path = s.vertices((1., 1.));
                    }
                    ShapeItem::Fill { color: Some(c), .. } if alpha.is_none() && c.source == ValueSource::Stored => alpha = Some(c.value[0] as f32),
                    ShapeItem::GradientFill { .. } => omitted.push("matte_gradient_alpha"),
                    ShapeItem::Stroke { .. } => omitted.push("matte_stroke"),
                    _ => return None,
                }
            }
            if !matches!(shape.position.source, ValueSource::Default | ValueSource::Stored) {
                return None;
            }
            omitted.push("matte_bezier_path");
            motions.push(motion);
            *stage = "plate_path_alpha";
            return Some(([0.; 2], shape.position.value, alpha?));
        }
        *stage = "plate_rect_missing";
        let PropNode::Group(rect) = contents.get("ADBE Vector Shape - Rect")? else { return None };
        *stage = "plate_rect_structure";
        let Some(craft_aep::ShapeItem::Rect { size: Some(size), .. }) = shape.items.first_mut() else { return None };
        let Some(craft_aep::ShapeDetail::RectPosition { position, .. }) = shape.details.first_mut() else { return None };
        motion.local_position = position.value;
        *stage = "plate_rect_size";
        motion.sizes = vector_curve(rect.get("ADBE Vector Rect Size"), size.value, (project, l), h, delay, omitted, "size_expression")?;
        *stage = "plate_rect_offset";
        motion.offset =
            vector_curve(rect.get("ADBE Vector Rect Position"), position.value, (project, l), h, delay, omitted, "rect_position_expression")?;
        if rectangle_receiver
            && let Some(PropNode::Group(group)) = v.get("ADBE Vector Transform Group")
            && ["ADBE Vector Anchor", "ADBE Vector Scale"]
                .iter()
                .any(|name| matches!(group.get(name),Some(PropNode::Property(p)) if p.expression_enabled()==Some(true)))
        {
            let tag = match resolve_plate((project, l, h, delay), group, rect, [shape.position.value, size.value, position.value], &motion) {
                Ok(resolved) => {
                    motion = resolved;
                    "matte_geometry_projected"
                }
                Err(tag) => tag,
            };
            if !omitted.contains(&tag) {
                omitted.push(tag);
            }
        }
        // Animated reveals can start at zero area. Use a nonempty sample for the
        // static bounds check while retaining every zero-size sample in the curve.
        if let Some((_, bounds)) = motion.sizes.iter().find(|(_, xy)| xy.iter().all(|v| *v >= 0.01)) {
            size.value = *bounds;
        }
        if size.source == ValueSource::Keyframed && !motion.sizes.is_empty() {
            size.source = ValueSource::Stored;
        }
        if position.source == ValueSource::Keyframed && !motion.offset.is_empty() {
            position.source = ValueSource::Stored;
        }
        *stage = "plate_rect_paint";
        for entry in contents.entries() {
            let PropNode::Group(g) = entry.node else { return None };
            let allowed: &[&str] = match entry.match_name.as_str() {
                "ADBE Vector Shape - Rect" => &["ADBE Vector Rect Size", "ADBE Vector Rect Position"],
                "ADBE Vector Graphic - Fill" => &["ADBE Vector Fill Color", "ADBE Vector Fill Opacity"],
                "ADBE Vector Graphic - Stroke" => continue,
                _ => return None,
            };
            if g.entries().iter().any(|e| !allowed.contains(&e.match_name.as_str())) {
                for tag in ["approximate_matte_bounds", "vector_properties"] {
                    if !omitted.contains(&tag) {
                        omitted.push(tag);
                    }
                }
            }
        }
        use craft_aep::ShapeItem::{Fill, Rect, Stroke};
        if !motion.fill_opacity.is_empty()
            && motion.fill_opacity.iter().all(|k| k.1 == 0.)
            && matches!(shape.items.as_slice(), [Rect { .. }, Stroke { .. }, Fill { .. }] | [Rect { .. }, Fill { .. }, Stroke { .. }])
        {
            // A disabled fill must not erase the stroke or turn it into a solid plate.
            shape.items.retain(|i| !matches!(i, Fill { .. }));
            motion.fill_opacity.clear();
        }
        if let [Rect { .. }, Stroke { stroke, .. }] = shape.items.as_slice() {
            *stage = "plate_rect_stroke";
            if stroke.join.value != craft_aep::StrokeJoin::Miter
                || stroke.miter_limit.as_ref().is_some_and(|m| m.source != ValueSource::Stored || m.value < 2.)
            {
                return None;
            }
            if let Some(dashes) = contents.find(&["ADBE Vector Graphic - Stroke", "ADBE Vector Stroke Dashes"])
                && !matches!(dashes, PropNode::Group(d) if d.entries().is_empty())
            {
                *stage = "plate_rect_dashes";
                return None;
            }
            let (rgba, width) = layers::vector_stroke(project, l, h, *v, stroke, &mut Default::default())?;
            motion.outline = Some(width);
            // Feed only the authored stroke alpha into the bounds check.
            // The projected path below retains the transparent interior.
            shape.items[1] =
                Fill { name: None, color: Some(craft_aep::Tracked { value: [f64::from(rgba[3]), 0., 0., 0.], source: ValueSource::Stored }) };
            omitted.push("matte_stroke_contour");
        } else if matches!(shape.items.as_slice(), [Rect { .. }, Stroke { .. }, Fill { .. }] | [Rect { .. }, Fill { .. }, Stroke { .. }]) {
            shape.items.retain(|i| !matches!(i, Stroke { .. }));
            if !omitted.contains(&"matte_stroke") {
                omitted.push("matte_stroke");
            }
        }
        motions.push(motion);
        *stage = "plate_rect_bounds";
        let (size, center, alpha) = translated_bounds(std::slice::from_ref(&shape))?;
        *stage = "plate_group_alpha";
        if groups.len() > 1 && alpha != 1. {
            return None;
        }
        if first.is_some() {
            additional.push((size, center))
        } else {
            first = Some((size, center, alpha));
        }
    }
    first
}
fn translated_bounds(groups: &[craft_aep::ShapeGroup]) -> Option<(XY, XY, f32)> {
    use craft_aep::{ShapeDetail, ShapeItem};
    let [g] = groups else { return None };
    let [ShapeItem::Rect { size: Some(size), .. }, ShapeItem::Fill { color: Some(color), .. }] = g.items.as_slice() else { return None };
    let [ShapeDetail::RectPosition { item_index: 0, position }] = g.details.as_slice() else { return None };
    if size.source != ValueSource::Stored
        || color.source != ValueSource::Stored
        || !size.value.iter().all(|n| (0.01..=16384.).contains(n))
        || ![position.source, g.position.source].iter().all(|s| matches!(s, ValueSource::Default | ValueSource::Stored))
        || !(0.0..=1.).contains(&color.value[0])
    {
        return None;
    }
    let center: XY = std::array::from_fn(|i| position.value[i] + g.position.value[i]);
    center.iter().all(|n| n.abs() <= 100_000.).then_some((size.value, center, color.value[0] as f32))
}

pub(super) fn shape_features(l: craft_aep::Layer<'_, '_>, reasons: &mut Vec<&'static str>) {
    use craft_aep::{PropNode, Property, ShapeItem};
    let groups = l.shape_groups();
    let mut tag = |v: &'static str| {
        if !reasons.contains(&v) {
            reasons.push(v)
        }
    };
    if groups.is_empty() {
        tag("no_group")
    }
    if groups.len() > 1 {
        tag("multiple_groups")
    }
    for g in groups.iter().take(16) {
        if g.items.iter().filter(|i| matches!(i, ShapeItem::Path { .. })).count() > 1 {
            tag("matte_multiple_paths");
        }
        for item in g.items.iter().take(16) {
            if let ShapeItem::Path { paths, .. } = item {
                match paths.as_slice() {
                    [] => tag("matte_path_empty"),
                    [s] if s.open || s.closed_flag != 1 => tag("matte_path_open"),
                    [s] if !(2..=512).contains(&s.vertex_count()) || !s.points.len().is_multiple_of(3) => tag("matte_path_limit"),
                    _ => (),
                }
            }
            if let ShapeItem::Fill { color: Some(c), .. } = item
                && c.source != ValueSource::Stored
            {
                tag("matte_fill_unstored");
            }
            if let ShapeItem::Stroke { stroke, .. } = item {
                if stroke.width.is_none() {
                    tag("default_width")
                }
                if stroke.color.is_none() {
                    tag("default_stroke")
                }
                if stroke.join.value != craft_aep::StrokeJoin::Miter {
                    tag("non_miter")
                }
            }
            tag(match item {
                ShapeItem::Rect { size: Some(size), .. } if size.source == ValueSource::Keyframed => "animated_rectangle",
                ShapeItem::Rect { .. } => "rectangle",
                ShapeItem::Path { paths, .. } if paths.len() > 1 => "animated_path",
                ShapeItem::Path { .. } => "path",
                ShapeItem::Stroke { .. } => "stroke",
                ShapeItem::Fill { color: None, .. } => "default_fill",
                ShapeItem::Fill { .. } => "fill",
                ShapeItem::GradientFill { .. } => "gradient",
                ShapeItem::RoundCorners { .. } => "round_corners",
                _ => "other_shape",
            });
        }
    }
    if let Some(PropNode::Group(root)) = l.properties().and_then(|g| g.get("ADBE Root Vectors Group")) {
        for group in root.entries().into_iter().take(16) {
            let PropNode::Group(v) = group.node else { continue };
            if let Some(PropNode::Group(t)) = v.get("ADBE Vector Transform Group") {
                for e in t.entries() {
                    if e.match_name != "ADBE Vector Position" {
                        tag("group_transform")
                    }
                    if matches!(e.node,PropNode::Property(p) if p.expression_enabled()==Some(true)) {
                        tag("group_expression")
                    }
                }
            }
            if let Some(PropNode::Group(contents)) = v.get("ADBE Vectors Group") {
                for item in contents.entries().into_iter().take(16) {
                    let PropNode::Group(g) = item.node else { continue };
                    for e in g.entries() {
                        let PropNode::Property(prop) = e.node else { continue };
                        if prop.expression_enabled() == Some(true) {
                            tag(match e.match_name.as_str() {
                                "ADBE Vector Rect Size" => "size_expression",
                                "ADBE Vector Rect Position" => "rect_position_expression",
                                "ADBE Vector Fill Color" => "fill_expression",
                                _ => "other_vector_expression",
                            });
                        }
                    }
                }
            }
        }
    }
    for (name, label) in [("ADBE Transform Group", "matte_transform_expression"), ("ADBE Root Vectors Group", "vector_expression")] {
        if let Some(PropNode::Group(group)) = l.properties().and_then(|g| g.get(name))
            && group
                .chunk()
                .descendants()
                .any(|(_, n)| n.is_list(b"tdbs") && Property::from_chunk(n).is_some_and(|p| p.expression_enabled() == Some(true)))
        {
            tag(label);
        }
    }
}

fn describe<'f, 'a>(
    p: &Project<'f, 'a>,
    source: Option<craft_aep::Layer<'f, 'a>>,
    h: &CompHeader,
    mode: MatteMode,
    nested: bool,
) -> Vec<&'static str> {
    let Some(l) = source else { return vec!["missing_source"] };
    let Some(info) = l.header() else { return vec!["header"] };
    let mut reasons = Vec::new();
    match mode {
        MatteMode::Alpha => (),
        MatteMode::AlphaInverted => reasons.push("matte_inverse"),
        MatteMode::Luma => reasons.push("luma"),
        MatteMode::LumaInverted => reasons.extend(["luma", "matte_inverse"]),
        _ => reasons.push("mode"),
    }
    for (blocked, tag) in [
        (info.parent_id.is_some(), "parent"),
        (info.is_auto_oriented(), "matte_orientation"),
        (info.is_three_d(), "3d"),
        (info.is_guide() || info.is_adjustment() || info.is_null_object(), "layer_flags"),
        (info.stretch_den == 0 || u32::try_from(info.stretch).ok() != Some(info.stretch_den), "stretch"),
        (active_effects(l), "effect"),
        (l.track_matte().is_some(), "chained_matte"),
        (!l.mask_atoms().is_empty(), "mask"),
        (super::literal::scan(l, false, false, false, h).is_none(), "expression_or_property"),
    ] {
        if blocked {
            reasons.push(tag);
        }
    }
    match info.layer_type {
        LayerType::Shape => {
            reasons.push("shape");
            shape_features(l, &mut reasons);
        }
        LayerType::Text => reasons.push("text"),
        LayerType::Av => {
            if let Some(comp) = p.layer_source(&l).and_then(|s| s.comp()) {
                reasons.push("precomp");
                if nested && let Some(ch) = comp.header() {
                    let mut active = comp.layers().take(129).filter(|v| v.header().is_some_and(|i| i.is_enabled() && !i.is_guide()));
                    match (active.next(), active.next()) {
                        (None, _) => reasons.push("empty_precomp"),
                        (Some(v), None) => reasons.extend(describe(p, Some(v), &ch, MatteMode::Alpha, false)),
                        _ => reasons.push("multiple_layers"),
                    }
                }
            } else if p.layer_source(&l).and_then(|s| s.footage()?.solid_argb).is_some() {
                reasons.push("solid")
            } else {
                reasons.push("media")
            }
        }
        _ => reasons.push("source_type"),
    }
    if reasons.len() == 1 && matches!(reasons[0], "solid" | "rectangle") {
        reasons.push("geometry_or_timing");
    }
    reasons
}

type XY = [f64; 2];
const MAX_CHILD_PLATES: usize = 12;
// Preserve the first and last key of every hold so adjacent moving
// segments interpolate exactly as they did before compaction.
fn compact_holds<T: PartialEq>(keys: &mut Vec<(i32, T)>) {
    let mut kept = Vec::with_capacity(keys.len());
    for key in std::mem::take(keys) {
        if let [.., (_, a), (_, b)] = kept.as_slice()
            && a == b
            && b == &key.1
        {
            kept.pop();
        }
        kept.push(key);
    }
    *keys = kept;
}
#[derive(Clone)]
struct Rectangle {
    pair_mode: Option<&'static str>,
    motions: Vec<PlateMotion>,
    part: usize,
    additional: Vec<(XY, XY)>,
    failure: Option<&'static str>,
    omitted: Vec<&'static str>,
    parent: Option<std::rc::Rc<Layer>>,
    inner: Option<(i32, Box<Rectangle>)>,
    siblings: Vec<Rectangle>,
    visible: Option<(i32, i32)>,
    center: XY,
    size: XY,
    scale: XY,
    rotation: f64,
    opacity: f64,
    inverted: bool,
    position: XY,
    positions: Vec<(i32, XY)>,
    rotations: Vec<(i32, f64)>,
    opacities: Vec<(i32, f64)>,
    scales: Vec<(i32, XY)>,
}

fn turn([x, y]: XY, degrees: f64) -> XY {
    let (s, c) = degrees.to_radians().sin_cos();
    [x * c - y * s, x * s + y * c]
}
fn sample<T: Copy>(curve: &[(i32, T)], fallback: T, time: i32, lerp: impl Fn(T, T, f64) -> T) -> T {
    let i = curve.partition_point(|v| v.0 < time);
    match (curve.get(..i).and_then(|v| v.last()), curve.get(i)) {
        (None, None) => fallback,
        (Some(k), None) | (None, Some(k)) => k.1,
        (Some((a, x)), Some((b, y))) => lerp(*x, *y, (f64::from(time) - f64::from(*a)) / (f64::from(*b) - f64::from(*a))),
    }
}
fn pair(a: XY, b: XY, f: f64) -> XY {
    [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f]
}

fn valid_matte_position(track: &[(i32, XY)]) -> bool {
    (1..=512).contains(&track.len())
        && track.windows(2).all(|k| k[0].0 < k[1].0)
        && track.iter().all(|(_, xy)| xy.iter().all(|v| v.abs() <= 100_000.))
}

#[test]
fn matte_position_requires_resolved_finite_ordered_samples() {
    assert!(valid_matte_position(&[(0, [80., 20.]), (24, [40., 60.])]));
    assert!(!valid_matte_position(&[]));
    assert!(!valid_matte_position(&[(0, [80., 20.]), (0, [40., 60.])]));
    assert!(!valid_matte_position(&[(0, [f64::NAN, 20.])]));
}

// The parent's position, scale and rotation are inherited. Parent effects
// and opacity do not contribute to matte alpha.
fn parent_frame<'f, 'a>(p: &Project<'f, 'a>, comp: &Comp<'f, 'a>, h: &CompHeader, duration: Rational, id: u32, pid: u32) -> Option<Layer> {
    let mut frame = Layer {
        matte_loss: vec![],
        masks: vec![],
        literal: Default::default(),
        composition: 0,
        alignment: 1,
        positions: vec![],
        rotations: vec![],
        opacities: vec![],
        id,
        position: [0.; 2],
        opacity: 100.,
        rotation: 0.,
        scale: 100.,
        keys: vec![],
        content: Content::Rectangle { size: [1.; 2], fill: [1.; 4], stroke: [0.; 4], width: 0. },
    };
    graph::parent::apply(p, comp, h, duration, id, pid, std::slice::from_mut(&mut frame)).ok()?;
    Some(frame)
}
fn parent_tags(frame: &Layer) -> Option<Vec<&'static str>> {
    let mut labels = frame.omitted_channels();
    if !frame.omitted_parent_expression() && !frame.omitted_animation() && labels.is_empty() {
        return Some(labels);
    }
    // A valid 2D chain can retain authored spatial tracks even when
    // another transform channel or a text measurement remains unresolved.
    if frame.keys.iter().all(|k| k.1 == 0.) && frame.scale == 0. {
        return None;
    }
    let hints = labels.iter().map(|label| parent_hint(label)).collect::<Vec<_>>();
    for hint in hints {
        if !labels.contains(&hint) {
            labels.push(hint);
        }
    }
    labels.extend(["approximate_matte_bounds", "matte_parent_expression"]);
    Some(labels)
}
fn inherit(frame: &Layer, at: i32, point: XY) -> XY {
    let v = |a: f64, b: f64, f: f64| a + (b - a) * f;
    let sy = sample(&frame.keys, frame.scale, at, v) / 100.;
    let sx = frame.horizontal_scale().map_or(sy, |w| sample(frame.horizontal_keys(), w, at, v) / 100.);
    let offset = sample(&frame.positions, frame.position, at, pair);
    let d = turn([point[0] * sx, point[1] * sy], sample(&frame.rotations, frame.rotation, at, v));
    [offset[0] + d[0], offset[1] + d[1]]
}
fn scalar_keys(mut keys: Vec<(i32, f64)>, start: f64, rate: f64, h: &CompHeader, range: std::ops::RangeInclusive<f64>) -> Option<Vec<(i32, f64)>> {
    if !range.contains(&start) || keys.iter().any(|k| !range.contains(&k.1)) {
        return None;
    }
    if rate != 0. {
        if !keys.is_empty() || !super::formula::zero_clock(h) || h.time_base.timescale == 0 || h.duration_units == 0 {
            return None;
        }
        let end = i32::try_from(h.duration_units).ok()?;
        let last = start + rate * f64::from(end) / f64::from(h.time_base.timescale);
        if !range.contains(&last) {
            return None;
        }
        keys.extend([(0, start), (end, last)]);
    }
    Some(keys)
}
impl Rectangle {
    fn read<'f, 'a>(
        p: &Project<'f, 'a>,
        comp: &Comp<'f, 'a>,
        l: craft_aep::Layer<'f, 'a>,
        h: &CompHeader,
        duration: Rational,
        mode: MatteMode,
        (allow_nested, trace): (bool, &mut Trace),
    ) -> Option<Self> {
        Self::read_plate(p, comp, l, h, duration, mode, (allow_nested, false, trace))
    }
    fn read_plate<'f, 'a>(
        p: &Project<'f, 'a>,
        comp: &Comp<'f, 'a>,
        l: craft_aep::Layer<'f, 'a>,
        h: &CompHeader,
        duration: Rational,
        mode: MatteMode,
        (allow_nested, paired, trace): (bool, bool, &mut Trace),
    ) -> Option<Self> {
        let stage = &mut trace.stop;
        *stage = "matte_mode";
        let inverted = match mode {
            MatteMode::Alpha => false,
            MatteMode::AlphaInverted => true,
            _ => return None,
        };
        let info = l.header()?;
        // Controllers publish values to expressions, but do not contribute
        // pixels to an alpha matte. Expression coverage is checked below.
        let effects = active_effects(l)
            && l.effects().iter().any(|e| {
                e.enabled() != Some(false)
                    && !matches!(e.match_name(), "ADBE Tint" | "ADBE Tritone")
                    && !(e.match_name() == "ADBE Fill" && alpha_preserving_fill(&p.effect_params(e)))
                    && !matches!(
                        e.match_name(),
                        "ADBE Color Control" | "ADBE Slider Control" | "ADBE Checkbox Control" | "ADBE Point Control" | "ADBE Angle Control"
                    )
            });
        if effects {
            trace.details.push("matte_active_effect");
            for fx in l.effects().iter().filter(|fx| fx.enabled() != Some(false)).take(32) {
                let family = match fx.match_name() {
                    "ADBE Fill" => "matte_fx_fill",
                    "ADBE Box Blur2" | "ADBE Box Blur" | "ADBE Gaussian Blur 2" => "matte_fx_blur",
                    "ADBE Geometry2" | "ADBE Geometry" => "matte_fx_transform",
                    "ADBE Set Matte3" => "matte_fx_track",
                    "ADBE Color Control" | "ADBE Slider Control" | "ADBE Checkbox Control" | "ADBE Point Control" | "ADBE Angle Control" => continue,
                    _ => "matte_fx_other",
                };
                if !trace.details.contains(&family) {
                    trace.details.push(family);
                }
            }
            trace.details.extend(effect_channels(p, l, true));
        }
        for (blocked, reason) in [
            (info.is_three_d(), "matte_3d"),
            (info.is_null_object(), "matte_null"),
            (info.is_adjustment(), "matte_adjustment"),
            (info.is_guide(), "matte_guide"),
            (info.stretch_den == 0 || u32::try_from(info.stretch).ok() != Some(info.stretch_den), "matte_stretch"),
            (effects && info.layer_type != LayerType::Shape, "matte_nonshape_effect"),
            (l.track_matte().is_some() && !paired, "matte_nested_matte"),
            (!l.mask_atoms().is_empty(), "matte_mask_stack"),
        ] {
            if blocked {
                *stage = reason;
                return None;
            }
        }
        let clock = h.time_base.timescale;
        *stage = "matte_window";
        let window = graph::timing::Window::new(&info, duration, clock, true).ok()?;
        *stage = "matte_transform";
        let tr = l.transform(h.width.into(), h.height.into())?;
        if !matches!(tr.anchor_fraction.source, ValueSource::Default | ValueSource::Stored)
            || [tr.position.source, tr.rotation_degrees.source, tr.scale_percent.source, tr.opacity_percent.source].contains(&ValueSource::Unreadable)
        {
            return None;
        }
        *stage = "matte_keys";
        let mut scales = layers::linear_keys(l, tr.scale_percent.source, "ADBE Scale", |v| {
            let xy = [*v.first()?, *v.get(1)?];
            xy.iter().all(|x| x.abs() <= 10.).then_some(xy)
        })?;
        let mut rotations = layers::linear_keys(l, tr.rotation_degrees.source, "ADBE Rotate Z", |v| v.first().copied())?;
        let mut opacities =
            layers::linear_keys(l, tr.opacity_percent.source, "ADBE Opacity", |v| v.first().copied().filter(|x| (0.0..=1.).contains(x)))?;
        let mut positions = layers::linear_keys(l, tr.position.source, "ADBE Position", |v| Some([*v.first()?, *v.get(1)?]))?;
        *stage = "matte_expression";
        let mut scan = super::literal::parent(l, h, false).map_err(|e| *stage = e.code()).ok()?;
        let mut omitted = Vec::new();
        if effects {
            omitted.extend(["matte_active_effect", "approximate_matte_bounds"]);
            omitted.extend(effect_channels(p, l, true));
        }
        if info.is_auto_oriented() {
            omitted.extend(["matte_orientation", "approximate_matte_bounds"]);
        }
        let mut additional = Vec::new();
        let mut motions = Vec::new();
        if scan.remap.is_some() {
            *stage = "matte_remap";
            return None;
        }
        if scan.skipped_animation && matches!(info.layer_type, LayerType::Av | LayerType::Text) && !effects && trace.depth > 0 {
            // Only auxiliary channels remain here. Transform, timing and mask
            // properties are checked separately, and the source must still
            // supply its own solid alpha or a fully projected child stack.
            omitted.extend(["matte_auxiliary_preview", "approximate_matte_bounds"]);
        } else if scan.skipped_animation {
            if info.layer_type != LayerType::Shape {
                *stage = "matte_auxiliary";
                return None;
            }
            let mut tags = vec![];
            shape_features(l, &mut tags);
            omitted.extend(tags.into_iter().filter(|s| matches!(*s, "other_vector_expression" | "fill_expression")));
        }
        super::controllers::apply(p, l, h, &mut scan, super::controllers::Scope::Matte);
        if scan.fx_channels.contains("matte_switch_unresolved") {
            *stage = "matte_switch_unresolved";
            return None;
        }
        if scan.fx_channels.contains("matte_switch_numeric") {
            omitted.push("matte_switch_numeric");
        }
        *stage = "matte_channels";
        if scan.animated != [positions.len(), scales.len(), rotations.len(), opacities.len()].iter().filter(|n| **n > 0).count() {
            return None;
        }
        graph::timing::shift(l, clock, window.delay, &mut [&mut rotations, &mut opacities], &mut positions).ok()?;
        if !scales.is_empty() {
            graph::timing::shift(l, clock, window.delay, &mut [], &mut scales).ok()?;
        }
        let mut inner = None;
        let mut siblings = vec![];
        *stage = "matte_anchor";
        let (size, center, alpha) = match info.layer_type {
            LayerType::Text if trace.depth > 0 && !effects => {
                *stage = "matte_text_metrics";
                // Preview the stored ink envelope of nested text only. This
                // is not the live glyph alpha or a substitute for a text layer.
                let [left, top, width, height] = super::measure_text(l)?;
                let [x, y, _] = tr.text_anchor_px();
                let [x, y] = if scan.omitted_channels().contains(&"anchor") {
                    *stage = "matte_ink_anchor";
                    let craft_aep::PropNode::Property(prop) = l.properties()?.find(&["ADBE Transform Group", "ADBE Anchor Point"])? else {
                        return None;
                    };
                    if prop.is_animated() || prop.expression_enabled() != Some(true) {
                        return None;
                    }
                    let expr = prop.expression()?;
                    let track = super::controllers::vector_expr::matte_position(p, l, h, &expr, [x, y], &mut trace.details)?;
                    let (point, motion) = PlateMotion::ink_anchor(&track)?;
                    if let Some(motion) = motion {
                        motions.push(motion);
                        omitted.push("matte_ink_anchor_motion");
                    }
                    omitted.push("matte_ink_anchor_resolved");
                    point
                } else {
                    [x, y]
                };
                omitted.extend(["matte_nested_ink_bounds", "approximate_matte_bounds"]);
                ([width, height], [left + width * 0.5 - x, top + height * 0.5 - y], 1.)
            }
            LayerType::Shape => {
                *stage = "matte_plates";
                let mut blocked = "plate_unknown";
                let Some((size, mut center, alpha)) =
                    plates(p, l, h, (window.delay, &mut blocked, trace.rectangle_receiver), &mut motions, &mut additional, &mut omitted)
                else {
                    trace.details.push(blocked);
                    shape_features(l, &mut trace.details);
                    return None;
                };
                // As in graph::parent, non-AV layer anchors use layer pixels.
                let [x, y, _] = tr.text_anchor_px();
                for c in std::iter::once(&mut center).chain(additional.iter_mut().map(|a| &mut a.1)) {
                    c[0] -= x;
                    c[1] -= y;
                    if !c.iter().all(|n| n.abs() <= 100_000.) {
                        return None;
                    }
                }
                (size, center, alpha)
            }
            LayerType::Av => {
                *stage = "matte_source_size";
                let (w, height) = p.layer_source_size(&l)?;
                let size = [f64::from(w), f64::from(height)];
                if w == 0 || height == 0 {
                    return None;
                }
                let source = p.layer_source(&l)?;
                let alpha = if let Some(comp) = source.comp() {
                    // One additional viewport can wrap an independently
                    // projectable plate. Never recurse through an unbounded graph.
                    if !allow_nested && trace.depth != 1 {
                        *stage = "matte_depth_limit";
                        return None;
                    }
                    *stage = "matte_child_rejected";
                    let mut nested = Trace {
                        rectangle_receiver: trace.rectangle_receiver,
                        depth: trace.depth + 1,
                        stop: "matte_child_layout",
                        ..Default::default()
                    };
                    let Some(mut children) = Self::children(p, &comp, h, window.source, inverted, &mut nested) else {
                        trace.details.push(nested.stop);
                        trace.details.extend(nested.details);
                        return None;
                    };
                    if !allow_nested {
                        *stage = "matte_nested_union";
                        if children.len() != 1 || children[0].pair_mode.is_some() {
                            return None;
                        }
                        omitted.push("matte_nested_viewport");
                    }
                    *stage = "matte_child_motion";
                    for child in &children {
                        if !child.additional.is_empty() {
                            return None;
                        }
                        if child.has_path() {
                            omitted.push("matte_child_path");
                        }
                        omitted.extend_from_slice(&child.omitted);
                    }
                    // Preserve adjacent receiver/source pairs in author order.
                    let child = children.remove(0);
                    siblings = children;
                    inner = Some((window.delay, Box::new(child)));
                    1.
                } else {
                    *stage = "matte_footage_alpha";
                    source.footage()?.solid_argb?[0]
                };
                let a = tr.anchor_px(size[0], size[1]);
                (size, [size[0] * 0.5 - a[0], size[1] * 0.5 - a[1]], alpha)
            }
            _ => return None,
        };
        if !(0.0..=1.).contains(&alpha) {
            return None;
        }
        for (_, v) in &mut opacities {
            *v *= f64::from(alpha);
        }
        let opacity = f64::from(alpha) * tr.opacity_percent.value / 100.;
        if !(0.0..=1.).contains(&opacity) {
            return None;
        }
        *stage = "matte_parent";
        let parent = if let Some(id) = info.parent_id {
            let frame = parent_frame(p, comp, h, duration, info.id, id)?;
            *stage = "matte_parent_channels";
            trace.details.extend(frame.omitted_channels().iter().map(|code| parent_hint(code)));
            omitted.extend(parent_tags(&frame)?);
            Some(std::rc::Rc::new(frame))
        } else {
            None
        };
        let mut r = Self {
            pair_mode: None,
            failure: None,
            motions,
            part: 0,
            additional,
            omitted,
            parent,
            inner,
            siblings,
            visible: window.visible,
            center,
            size,
            scale: [tr.scale_percent.value[0] / 100., tr.scale_percent.value[1] / 100.],
            rotation: tr.rotation_degrees.value,
            position: [tr.position.value[0], tr.position.value[1]],
            positions,
            scales,
            rotations,
            opacities,
            opacity,
            inverted,
        };
        // Duplicate the viewport, not the source contents. Each mask samples
        // one child through the same outer transform and clipping rectangle.
        if !r.siblings.is_empty() {
            r.additional.resize(r.siblings.len(), (r.size, r.center));
            r.omitted.push("matte_child_union");
        }
        *stage = "matte_formula";
        let hints = scan.omitted_channels();
        if scan.position.is_empty()
            && r.positions.is_empty()
            && hints.contains(&"position")
            && let Some(craft_aep::PropNode::Property(prop)) = l.properties().and_then(|v| v.find(&["ADBE Transform Group", "ADBE Position"]))
            && !prop.is_animated()
            && prop.expression_enabled() == Some(true)
        {
            if let Some(track) = super::controllers::shape_vector(p, l, h, prop, r.position, window.delay, &[])
                .or_else(|| super::controllers::vector_expr::matte_position(p, l, h, &prop.expression()?, r.position, &mut trace.details))
                .filter(|track| valid_matte_position(track))
            {
                scan.position = track;
                r.omitted.push("matte_position_projected");
            } else if let Some(body) = prop.expression().filter(|s| s.len() <= 4096) {
                let mut tags = std::collections::BTreeSet::new();
                super::controllers::vector_expr::trace_rect(p, l, h, &body, &mut tags);
                trace.details.extend(tags.into_iter().take(8));
            }
        }
        if scan.scale.is_empty()
            && r.scales.is_empty()
            && hints.contains(&"scale")
            && let Some(craft_aep::PropNode::Property(prop)) = l.properties().and_then(|v| v.find(&["ADBE Transform Group", "ADBE Scale"]))
            && !prop.is_animated()
            && prop.expression_enabled() == Some(true)
            && let Some(expr) = prop.expression()
            && let Some(track) = super::controllers::vector_expr::matte_position(p, l, h, &expr, r.scale.map(|n| n * 100.), &mut trace.details)
            && valid_matte_position(&track)
            && track.iter().all(|(_, v)| v.iter().all(|n| n.abs() <= 1000.))
        {
            scan.scale = track;
            r.omitted.push("matte_scale_projected");
        }
        if r.expressions(scan, f64::from(alpha), h).is_none() {
            trace.details.extend(r.omitted.iter().copied().filter(|code| code.starts_with("matte_unresolved_")));
            trace.details.extend(hints.into_iter().take(24));
            return None;
        }
        Some(r)
    }
    fn expressions(&mut self, scan: super::literal::Inspection, alpha: f64, h: &CompHeader) -> Option<()> {
        // Only retain an unhandled expression over an existing authored
        // motion channel. An unresolved static mask could hide all text.
        if scan.skipped_parent_expression {
            let labels = scan.omitted_channels();
            for &label in &labels {
                let unresolved = match label {
                    "position" => self.positions.is_empty() && scan.position.is_empty(),
                    "scale" => self.scales.is_empty() && scan.scale.is_empty(),
                    "opacity" => self.opacities.is_empty() && scan.opacity.is_none(),
                    "rotation" => self.rotations.is_empty() && scan.rotation.is_none(),
                    "anchor" => !self.omitted.contains(&"matte_ink_anchor_resolved"),
                    "orientation" | "unknown" | "timing" => true,
                    _ => false,
                };
                if unresolved {
                    self.omitted.push(match label {
                        "position" => "matte_unresolved_position",
                        "scale" => "matte_unresolved_scale",
                        "opacity" => "matte_unresolved_opacity",
                        "rotation" => "matte_unresolved_rotation",
                        "anchor" => "matte_unresolved_anchor",
                        "timing" => "matte_unresolved_timing",
                        _ => "matte_unresolved_other",
                    });
                    return None;
                }
            }
            self.omitted.push("matte_transform_expression");
            self.omitted.extend(labels);
        }
        if !scan.position.is_empty() {
            self.positions = scan.position;
        }
        if !scan.scale.is_empty() {
            self.scales = scan.scale.into_iter().map(|(t, [x, y])| (t, [x / 100., y / 100.])).collect();
        }
        if let Some(x) = scan.opacity {
            self.opacity = x * alpha / 100.;
            self.opacities =
                scalar_keys(scan.opacity_keys, x, scan.opacity_rate, h, 0.0..=100.)?.into_iter().map(|(t, v)| (t, v * alpha / 100.)).collect();
        }
        if let Some(x) = scan.rotation {
            self.rotation = x;
            self.rotations = scalar_keys(scan.rotation_keys, x, scan.rotation_rate, h, -100_000.0..=100_000.)?;
        }
        Some(())
    }
    // Each group has a separate path, local motion and opacity. Layer
    // opacity applies after union, so splitting needs unit layer opacity.
    fn split_groups(mut self) -> Result<Vec<Self>, &'static str> {
        if self.additional.is_empty() {
            return Ok(vec![self]);
        }
        if self.additional.len() >= MAX_CHILD_PLATES {
            return Err("matte_split_limit");
        }
        if self.inner.is_some() || !self.siblings.is_empty() || self.part != 0 || self.motions.len() != self.additional.len() + 1 {
            return Err("matte_split_structure");
        }
        if self.opacity != 1. || self.opacities.iter().any(|k| k.1 != 1.) {
            return Err("matte_split_opacity");
        }
        let rest = std::mem::take(&mut self.additional);
        let motions = std::mem::take(&mut self.motions);
        let mut tags = std::mem::take(&mut self.omitted);
        tags.push("matte_split_groups");
        let mut parts = Vec::with_capacity(motions.len());
        for ((size, center), motion) in std::iter::once((self.size, self.center)).chain(rest).zip(motions) {
            let mut part = self.clone();
            part.size = size;
            part.center = center;
            part.motions.push(motion);
            part.omitted = std::mem::take(&mut tags);
            parts.push(part);
        }
        Ok(parts)
    }
    fn pair_groups(receiver: Self, coverage: Self, mode: &'static str) -> Result<Vec<Self>, &'static str> {
        if receiver.additional.len() + coverage.additional.len() + 2 > MAX_CHILD_PLATES {
            return Err("matte_pair_plate_limit");
        }
        let mut receivers = receiver.split_groups()?;
        let mut sources = coverage.split_groups()?;
        for (i, part) in receivers.iter_mut().enumerate() {
            part.pair_mode = Some(if i == 0 { "subtractpair" } else { "pairadd" });
        }
        for part in &mut sources {
            part.pair_mode = Some("pairmatte");
        }
        sources.last_mut().ok_or("matte_pair_missing_source")?.pair_mode = Some(mode);
        receivers.first_mut().ok_or("matte_pair_receiver_blocked")?.omitted.push("matte_pair_projected");
        receivers.extend(sources);
        Ok(receivers)
    }
    // A precomposition is a raster viewport. Admit a bounded stack of normal layers
    // with a bounded optional second viewport around a single plate.
    fn children<'f, 'a>(
        p: &Project<'f, 'a>,
        comp: &Comp<'f, 'a>,
        parent: &CompHeader,
        duration: Rational,
        inverted: bool,
        trace: &mut Trace,
    ) -> Option<Vec<Self>> {
        let h = comp.header()?;
        if h.time_base != parent.time_base
            || h.pixel_aspect.num <= 0
            || h.pixel_aspect.num != h.pixel_aspect.den
            || !graph::covers(comp.duration_ratio()?, duration)
        {
            return None;
        }
        let mut children = vec![];
        let mut layers = 0;
        for (idx, l) in comp.layers().enumerate() {
            let info = l.header()?;
            if idx >= 128 || info.is_solo() {
                return None;
            }
            if info.is_enabled() && !info.is_guide() {
                let nested = l.track_matte();
                layers += 1 + usize::from(nested.is_some());
                if layers > MAX_CHILD_PLATES {
                    trace.stop = "matte_child_limit";
                    return None;
                }
                if info.blend_mode != craft_aep::BlendMode::Normal || info.is_auto_oriented() {
                    trace.stop = "matte_child_blend";
                    return None;
                }
                let Some(matte) = nested else {
                    let plate = Self::read(p, comp, l, &h, duration, MatteMode::Alpha, (false, trace)).or_else(|| {
                        trace.details.push("matte_child_single_blocked");
                        None
                    })?;
                    let parts = plate.split_groups().map_err(|tag| trace.stop = tag).ok()?;
                    if children.len() + parts.len() > MAX_CHILD_PLATES {
                        trace.stop = "matte_split_limit";
                        return None;
                    }
                    children.extend(parts);
                    continue;
                };
                trace.stop = "matte_pair_outer_mode";
                if !inverted {
                    return None;
                }
                trace.stop = "matte_pair_inner_mode";
                let mode = pair_source_mode(matte.mode)?;
                trace.details.push(if mode == "intersect" { "matte_pair_alpha" } else { "matte_pair_inverse" });
                trace.stop = "matte_pair_missing_source";
                let source = if let Some(id) = matte.layer {
                    if id == info.id {
                        return None;
                    }
                    let mut selected = comp.layers().take(128).filter(|c| c.header().is_some_and(|v| v.id == id));
                    let source = selected.next()?;
                    if selected.next().is_some() {
                        return None;
                    }
                    source
                } else {
                    comp.layers().nth(idx.checked_sub(1)?)?
                };
                let sh = source.header()?;
                if source.track_matte().is_some() || sh.is_auto_oriented() || sh.blend_mode != craft_aep::BlendMode::Normal {
                    trace.stop = "matte_pair_source_stack";
                    return None;
                }
                // Neither plate may recurse. Append only after both resolve.
                let receiver = Self::read_plate(p, comp, l, &h, duration, MatteMode::Alpha, (false, true, trace)).or_else(|| {
                    trace.details.push("matte_pair_receiver_blocked");
                    None
                })?;
                let coverage = Self::read(p, comp, source, &h, duration, matte.mode, (false, trace)).or_else(|| {
                    trace.details.push("matte_pair_source_blocked");
                    None
                })?;
                let parts = Self::pair_groups(receiver, coverage, mode).map_err(|tag| trace.stop = tag).ok()?;
                if children.len() + parts.len() > MAX_CHILD_PLATES {
                    trace.stop = "matte_pair_plate_limit";
                    return None;
                }
                children.extend(parts);
            }
        }
        (!children.is_empty()).then_some(children)
    }
    fn active_child(&self) -> Option<(&i32, &Self)> {
        let (delay, child) = self.inner.as_ref()?;
        let selected = if self.part == 0 { child.as_ref() } else { self.siblings.get(self.part - 1)? };
        Some((delay, selected))
    }
    fn has_path(&self) -> bool {
        self.motions.get(self.part).is_some_and(|m| !m.path.is_empty() || m.outline.is_some())
            || self.active_child().is_some_and(|(_, child)| child.has_path())
    }
    fn alpha(&self, t: i32) -> Option<f64> {
        if self.visible.is_some_and(|(a, b)| t < a || t >= b) {
            return Some(0.);
        }
        let blend = |x: f64, y: f64, f: f64| x + (y - x) * f;
        let group = self.motions.get(self.part).map_or(1., |m| sample(&m.opacity, 1., t, blend) * sample(&m.fill_opacity, 1., t, blend));
        let a = group * sample(&self.opacities, self.opacity, t, blend);
        if let Some((delay, child)) = self.active_child() {
            return Some(a * child.alpha(t.checked_sub(*delay)?)?);
        }
        Some(a)
    }
    fn times(&self, delay: i32, out: &mut Vec<i32>) -> Option<()> {
        // Preserve the last visible sample and the first hidden sample.
        let mut add = |t: i32| {
            let u = t.checked_add(delay)?;
            if u >= 0 {
                out.push(u)
            }
            Some(())
        };
        if let Some((a, b)) = self.visible {
            if a > 0 {
                add(a - 1)?;
            }
            add(a)?;
            add(b - 1)?;
            add(b)?;
        }
        for t in self.rotations.iter().chain(&self.opacities).map(|k| k.0).chain(self.scales.iter().chain(&self.positions).map(|k| k.0)) {
            add(t)?;
        }
        if let Some(frame) = &self.parent {
            for t in frame.keys.iter().chain(frame.horizontal_keys()).chain(&frame.rotations).map(|k| k.0).chain(frame.positions.iter().map(|k| k.0))
            {
                add(t)?;
            }
        }
        if let Some(m) = self.motions.get(self.part) {
            for (t, _) in m.opacity.iter().chain(&m.fill_opacity) {
                add(*t)?;
            }
            for (t, _) in m.sizes.iter().chain(&m.group).chain(&m.offset) {
                add(*t)?;
            }
            if let Some(tr) = &m.transform {
                for (t, _) in tr.scale.iter().chain(&tr.anchor) {
                    add(*t)?;
                }
            }
        }
        if let Some((d, child)) = self.active_child() {
            child.times(delay.checked_add(*d)?, out)?;
        }
        Some(())
    }
    fn projection_limit(&self, l: &Layer) -> Option<&'static str> {
        if self.additional.len() + l.masks.len() >= 16 {
            return Some("matte_count_limit");
        }
        if self.additional.is_empty() {
            return None;
        }
        // Alpha plates union through add. Inverse alpha multiplies the
        // complement of each plate. A pre-existing receiver mask would
        // need a separate group pass for non-inverted union.
        if l.masks.len() > usize::from(l.literal.fx_channels.contains("vector_plate")) && !self.inverted {
            return Some("matte_receiver_masks");
        }
        if self.opacity != 1. || self.opacities.iter().any(|k| k.1 != 1.) {
            return Some("matte_group_opacity");
        }
        None
    }
    // An effect may create the entire reveal. Applying its stationary
    // pre-effect bounds can suppress all text. Consider the projected group
    // together, including opacity and visibility, before attaching any path.
    fn unresolved_static_effect(&self, masks: &[Mask]) -> bool {
        self.omitted.contains(&"matte_active_effect")
            && masks.iter().all(|m| m.keys.windows(2).all(|w| w[0].1 == w[1].1) && m.edges.windows(2).all(|w| w[0].1 == w[1].1))
    }
    fn project_all(&mut self, l: &Layer, h: &CompHeader, duration: Rational) -> Option<Vec<Mask>> {
        self.failure = None;
        if self.projection_limit(l).is_some() {
            return None;
        }
        if self.additional.is_empty() {
            return Some(vec![self.project(l, h, duration, &mut "")?]);
        }
        let saved = (self.size, self.center);
        let mut masks = vec![];
        let mut budget = 8192usize;
        for (index, plate) in std::iter::once(saved).chain(self.additional.iter().copied()).enumerate() {
            self.part = index;
            (self.size, self.center) = plate;
            let pair_mode = self.active_child().and_then(|(_, child)| child.pair_mode);
            let mut reason = "alpha_clock";
            let projected = self.project(l, h, duration, &mut reason);
            if projected.is_none() {
                self.failure = Some(reason);
            }
            self.part = 0;
            (self.size, self.center) = saved;
            let mut mask = projected?;
            if self.inner.is_some() && self.omitted.contains(&"matte_split_groups") {
                // FilmCraft samples edge opacity at geometry keys. Only
                // remove a held vertex when the edge is held as well.
                let mut samples = mask.keys.into_iter().zip(mask.edges).map(|((t, v), (_, e))| (t, (v, e))).collect();
                compact_holds(&mut samples);
                (mask.keys, mask.edges) = samples.into_iter().map(|(t, (v, e))| ((t, v), (t, e))).unzip();
                if self.omitted.contains(&"matte_geometry_projected") {
                    super::graph::timing::compact_motion(&mut mask.keys, &mut mask.edges);
                }
            }
            for (_, vertices) in &mask.keys {
                if vertices.len() > budget {
                    self.failure = Some("alpha_vertex_budget");
                    return None;
                }
                budget -= vertices.len();
            }
            if let Some(mode) = pair_mode {
                if !self.inverted {
                    return None;
                }
                mask.mode = mode;
            } else if !self.inverted {
                mask.mode = "add";
            }
            masks.push(mask);
        }
        Some(masks)
    }
    fn project(&self, l: &Layer, h: &CompHeader, duration: Rational, reason: &mut &'static str) -> Option<Mask> {
        if l.masks.len() >= 16 {
            return None;
        }
        let mut times = vec![0];
        self.times(0, &mut times)?;
        if self.parent.is_some()
            || self
                .motions
                .get(self.part)
                .is_some_and(|m| [m.opacity.len(), m.fill_opacity.len(), self.opacities.len()].iter().filter(|&&n| n > 1).count() > 1)
            || self.motions.get(self.part).and_then(|m| m.transform.as_ref()).is_some_and(|tr| tr.scale.len() > 1)
            || (!self.scales.is_empty() && !self.motions.is_empty())
            || self.inner.is_some()
            || !self.rotations.is_empty()
            || !l.rotations.is_empty()
            || !l.keys.is_empty()
            || !l.horizontal_keys().is_empty()
        {
            let step = usize::try_from(h.time_base.frame_duration).ok()?;
            let end = i32::try_from((i128::from(duration.num) * i128::from(h.time_base.timescale)).checked_div(i128::from(duration.den))?).ok()?;
            if step == 0 || end <= 0 || end as usize / step >= 512 {
                return None;
            }
            times.extend((0..end).step_by(step));
            times.push(end);
        }
        for curve in [&l.rotations[..], &l.keys[..], l.horizontal_keys()] {
            times.extend(curve.iter().map(|v| v.0));
        }
        times.extend(l.positions.iter().map(|v| v.0));
        times.sort_unstable();
        times.dedup();
        *reason = "alpha_time_limit";
        if times.len() > 512 {
            return None;
        }
        let source = self.active_child().map_or(self, |(_, child)| child);
        *reason = "alpha_path_budget";
        if source.motions.get(source.part).is_some_and(|m| m.path.len() * times.len() > 8192) {
            return None;
        }
        let mut keys = vec![];
        let mut edges = vec![];
        for t in times {
            let v = |a: f64, b: f64, f| a + (b - a) * f;
            let sy = sample(&l.keys, l.scale, t, v) / 100.;
            let sx = l.horizontal_scale().map_or(sy, |w| sample(l.horizontal_keys(), w, t, v) / 100.);
            let angle = sample(&l.rotations, l.rotation, t, v);
            let origin = sample(&l.positions, l.position, t, pair);
            let pos = sample(&self.positions, self.position, t, pair);
            *reason = if sx == 0. || sy == 0. {
                "alpha_zero_scale"
            } else if source.motions.get(source.part).is_some_and(|m| m.outline.is_some()) {
                "alpha_outline_clip"
            } else if source.has_path() {
                "alpha_curve_clip"
            } else {
                "alpha_plate_clip"
            };
            let vertices = self.vertices(origin, pos, [sx, sy], angle, t)?;
            if self.inner.is_some()
                || self.visible.is_some()
                || !self.opacities.is_empty()
                || self.motions.get(self.part).is_some_and(|m| !m.opacity.is_empty() || !m.fill_opacity.is_empty())
            {
                edges.push((t, [self.alpha(t)?, 0., 0.]));
            }
            keys.push((t, vertices));
        }
        if self.inner.is_some() && !self.has_path() {
            normalize_clipped(&mut keys)?;
        }
        Some(Mask {
            edges,
            keys,
            opacity: self.opacity,
            inverted: false,
            mode: if self.inverted { "subtract" } else { "intersect" },
            feather: 0.,
            expansion: 0.,
        })
    }
    fn local_corners(&self, t: i32) -> Option<[XY; 4]> {
        self.local_polygon(t)?.try_into().ok()
    }
    fn local_polygon(&self, t: i32) -> Option<Vec<XY>> {
        let (mut size, mut center) = (self.size, self.center);
        if let Some(m) = self.motions.get(self.part) {
            size = sample(&m.sizes, size, t, pair);
            for curve in [&m.offset, &m.group] {
                let delta = sample(curve, [0.; 2], t, pair);
                center[0] += delta[0];
                center[1] += delta[1];
            }
        }
        let mut corners = if let Some((delay, child)) = self.active_child() {
            let at = t.checked_sub(*delay)?;
            let position = sample(&child.positions, child.position, at, pair);
            let points = child.vertices([0.; 2], position, [1.; 2], 0., at)?;
            clip_plate(points.into_iter().map(|v| [v[0], v[1]]).collect(), self.size)?
        } else {
            vec![[0., 0.], [size[0], 0.], size, [0., size[1]]]
        };
        for p in &mut corners {
            for (i, v) in p.iter_mut().enumerate() {
                *v += center[i] - size[i] * 0.5;
            }
        }
        Some(corners)
    }
    fn vertices(&self, origin: XY, pos: XY, [sx, sy]: XY, angle: f64, t: i32) -> Option<Vec<[f64; 6]>> {
        let scale = sample(&self.scales, self.scale, t, pair);
        let rotation = sample(&self.rotations, self.rotation, t, |a, b, f| a + (b - a) * f);
        let project = |point: XY| {
            let [x, y] = self.motions.get(self.part).map_or(point, |m| m.transform_point(point, self.center, t));
            let a = turn([x * scale[0], y * scale[1]], rotation);
            let pt = [a[0] + pos[0], a[1] + pos[1]];
            let projected = self.parent.as_ref().map_or(pt, |p| inherit(p, t, pt));
            let b = turn([projected[0] - origin[0], projected[1] - origin[1]], -angle);
            let (x, y) = (b[0] / sx, b[1] / sy);
            if !(x.abs() <= 100_000. && y.abs() <= 100_000.) {
                return None;
            }
            Some([x, y])
        };
        let mut points = vec![];
        if let Some((delay, child)) = self.active_child().filter(|(_, child)| child.has_path()) {
            // Convex hull containment keeps the complete Bezier curve inside
            // the viewport. A crossing would require proper curve clipping.
            let at = t.checked_sub(*delay)?;
            let position = sample(&child.positions, child.position, at, pair);
            let mut contour = child.vertices([0.; 2], position, [1.; 2], 0., at)?;
            clip_ring(&mut contour, self.size);
            let map = |mut p: XY| {
                for (i, v) in p.iter_mut().enumerate() {
                    if !(0.0..=self.size[i]).contains(v) {
                        return None;
                    }
                    *v += self.center[i] - self.size[i] * 0.5;
                }
                project(p)
            };
            for [x, y, ix, iy, ox, oy] in contour {
                let [a, b] = map([x, y])?;
                let [c, d] = map([x + ix, y + iy])?;
                let [e, f] = map([x + ox, y + oy])?;
                let point = [a, b, c - a, d - b, e - a, f - b];
                if point.iter().any(|v| v.abs() > 100_000.) {
                    return None;
                }
                points.push(point);
            }
        } else if let Some(width) = self.motions.get(self.part).and_then(|m| m.outline) {
            for p in stroke_ring(self.local_corners(t)?, width)? {
                let [x, y] = project(p)?;
                points.push([x, y, 0., 0., 0., 0.]);
            }
        } else if let Some(m) = self.motions.get(self.part).filter(|m| !m.path.is_empty()) {
            let d = sample(&m.group, [0.; 2], t, pair);
            let map = |[x, y]: XY| project([x + self.center[0] + d[0], y + self.center[1] + d[1]]);
            for v in &m.path {
                let [x, y] = map(v.position)?;
                let [a, b] = map(v.in_handle)?;
                let [c, d] = map(v.out_handle)?;
                let point = [x, y, a - x, b - y, c - x, d - y];
                if point.iter().any(|v| v.abs() > 100_000.) {
                    return None;
                }
                points.push(point);
            }
        } else {
            for p in self.local_polygon(t)? {
                let [x, y] = project(p)?;
                points.push([x, y, 0., 0., 0., 0.]);
            }
        }
        Some(points)
    }
}
// A rectangle gains at most four vertices per nested raster viewport.
// Intersect each half plane in child pixels, before the outer transform.
// Only straight, convex plates take this route, never paths or stroke rings.
fn clip_plate(mut polygon: Vec<XY>, size: XY) -> Option<Vec<XY>> {
    if !(3..=12).contains(&polygon.len()) || !size.iter().all(|v| v.is_finite() && *v > 0.) {
        return None;
    }
    let clamp = |p: XY| [p[0].clamp(0., size[0]), p[1].clamp(0., size[1])];
    if polygon.len() == 4
        && polygon[0][1] == polygon[1][1]
        && polygon[1][0] == polygon[2][0]
        && polygon[2][1] == polygon[3][1]
        && polygon[3][0] == polygon[0][0]
    {
        polygon.iter_mut().for_each(|p| *p = clamp(*p));
        return Some(polygon);
    }
    for (axis, bound, lower) in [(0, 0., true), (0, size[0], false), (1, 0., true), (1, size[1], false)] {
        let inside = |p: XY| if lower { p[axis] >= bound } else { p[axis] <= bound };
        if polygon.iter().all(|&p| inside(p)) {
            continue;
        }
        let mut out = Vec::with_capacity(polygon.len() + 1);
        let mut prev = *polygon.last()?;
        for &p in &polygon {
            if inside(prev) != inside(p) {
                let mut crossing = pair(prev, p, (bound - prev[axis]) / (p[axis] - prev[axis]));
                crossing[axis] = bound;
                out.push(crossing);
            }
            if inside(p) {
                out.push(p);
            }
            prev = p;
        }
        out.dedup();
        if out.len() > 1 && out.first() == out.last() {
            out.pop();
        }
        if out.len() < 3 {
            // Keep the clock and zero area at the viewport boundary.
            let p = clamp(out.first().copied().unwrap_or(polygon[0]));
            return Some(vec![p; 4]);
        }
        if out.len() > 12 {
            return None;
        }
        polygon = out;
    }
    Some(polygon)
}

// Clipping can change the number and first index of corners across a
// reveal. Zero-length edges preserve the exact polygon at authored samples.
fn normalize_clipped(keys: &mut [(i32, Vec<[f64; 6]>)]) -> Option<()> {
    let count = keys.iter().map(|k| k.1.len()).max()?;
    if count > 12 || count * keys.len() > 8192 {
        return None;
    }
    if count == 4 && keys.iter().all(|k| k.1.len() == count) {
        return Some(());
    }
    for (_, v) in keys.iter_mut() {
        if v.len() < 3 {
            return None;
        }
        if v.len() < count {
            *v = (0..count).map(|i| v[i * v.len() / count]).collect();
        }
    }
    for i in 1..keys.len() {
        let (past, current) = keys.split_at_mut(i);
        let a = &past[i - 1].1;
        let b = &mut current[0].1;
        let distance = |offset: usize| {
            a.iter()
                .enumerate()
                .map(|(j, p)| {
                    let q = b[(j + offset) % count];
                    (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2)
                })
                .sum::<f64>()
        };
        let shift = (0..count).min_by(|&x, &y| distance(x).total_cmp(&distance(y)))?;
        b.rotate_left(shift);
    }
    Some(())
}

// Clipping both axis-aligned loops retains the retraced bridge, including
// when one or both loops collapse at a viewport edge.
fn clip_ring(points: &mut [[f64; 6]], size: XY) {
    if points.len() == 10
        && points.as_chunks::<5>().0.iter().all(|ring| {
            ring[0] == ring[4] && ring.iter().all(|p| p[2..] == [0.; 4]) && ring.windows(2).all(|w| w[0][0] == w[1][0] || w[0][1] == w[1][1])
        })
        && size.iter().all(|s| *s > 0.)
    {
        for p in points {
            for i in 0..2 {
                p[i] = p[i].clamp(0., size[i]);
            }
        }
    }
}

// An outer loop and a reversed inner loop share a retraced bridge. Both
// even-odd and nonzero fills leave the interior transparent.
fn stroke_ring([a, _, c, _]: [XY; 4], width: f64) -> Option<[XY; 10]> {
    let [x, y] = a;
    let [u, v] = c;
    if !(width > 0. && u > x && v > y) {
        return None;
    }
    let r = width * 0.5;
    let dx = r.min((u - x) * 0.5);
    let dy = r.min((v - y) * 0.5);
    Some([
        [x - r, y - r],
        [u + r, y - r],
        [u + r, v + r],
        [x - r, v + r],
        [x - r, y - r],
        [x + dx, y + dy],
        [x + dx, v - dy],
        [u - dx, v - dy],
        [u - dx, y + dy],
        [x + dx, y + dy],
    ])
}

fn pair_source_mode(mode: MatteMode) -> Option<&'static str> {
    match mode {
        MatteMode::Alpha => Some("intersect"),
        MatteMode::AlphaInverted => Some("subtract"),
        _ => None,
    }
}

#[test]
fn nested_source_mode_requires_alpha_coverage() {
    assert_eq!(pair_source_mode(MatteMode::Alpha), Some("intersect"));
    assert_eq!(pair_source_mode(MatteMode::AlphaInverted), Some("subtract"));
    assert_eq!(pair_source_mode(MatteMode::Luma), None);
    assert_eq!(pair_source_mode(MatteMode::LumaInverted), None);
}

#[test]
fn stroke_matte_retains_hollow_interior() {
    let corners = [[0., 0.], [20., 0.], [20., 10.], [0., 10.]];
    let ring = stroke_ring(corners, 2.);
    assert!(ring.is_some_and(|points| {
        let twice_area = points.iter().zip(points.iter().cycle().skip(1)).map(|(a, b)| a[0] * b[1] - a[1] * b[0]).sum::<f64>();
        twice_area == 2. * (22. * 12. - 18. * 8.)
    }));
    assert!(stroke_ring(corners, 10.).is_some_and(|p| p[5] == p[6]));
    assert!(stroke_ring(corners, 0.).is_none());
    if let Some(p) = ring {
        let mut v = p.map(|[x, y]| [x, y, 0., 0., 0., 0.]);
        clip_ring(&mut v, [12., 8.]);
        assert_eq!(&v[0][..2], &[0., 0.]);
        assert_eq!(&v[2][..2], &[12., 8.]);
        assert_eq!(v[0], v[4]);
        assert_eq!(v[5], v[9]);
    }
}

#[cfg(test)]
fn synthetic_plate() -> Rectangle {
    Rectangle {
        pair_mode: None,
        failure: None,
        motions: vec![],
        part: 0,
        additional: vec![],
        omitted: vec![],
        parent: None,
        inner: None,
        siblings: vec![],
        visible: None,
        center: [0., 0.],
        size: [100., 60.],
        scale: [1., 1.],
        rotation: 0.,
        opacity: 1.,
        inverted: false,
        position: [0., 0.],
        positions: vec![],
        rotations: vec![],
        scales: vec![],
        opacities: vec![],
    }
}
#[test]
fn rotated_plate_clips_at_child_edges_before_outer_transform() -> Result<(), &'static str> {
    let mut child = synthetic_plate();
    child.size = [70. * 2_f64.sqrt(); 2];
    child.rotation = 45.;
    child.positions = vec![(0, [50., 50.]), (10, [-100., 50.])];
    let mut viewport = synthetic_plate();
    viewport.size = [100.; 2];
    viewport.scale = [2., 3.];
    viewport.inner = Some((5, Box::new(child)));
    let at = |t| viewport.vertices([0.; 2], [100., 150.], [1.; 2], 0., t).ok_or("vertices");
    let mut keys = vec![(5, at(5)?), (10, at(10)?), (15, at(15)?)];
    assert_eq!(keys[0].1.len(), 8);
    assert!(keys[0].1.iter().all(|p| (0.0..=200.).contains(&p[0]) && (0.0..=300.).contains(&p[1])));
    let area = |v: &[[f64; 6]]| v.iter().zip(v.iter().cycle().skip(1)).map(|(a, b)| a[0] * b[1] - a[1] * b[0]).sum::<f64>().abs() / 2.;
    let areas = keys.iter().map(|(_, v)| area(v)).collect::<Vec<_>>();
    assert!((areas[0] - 8200. * 6.).abs() < 1e-6);
    assert!(areas[1] > 0. && areas[1] < areas[0]);
    assert_eq!(areas[2], 0.);
    normalize_clipped(&mut keys).ok_or("normalize")?;
    for ((_, v), expected) in keys.iter().zip(areas) {
        assert_eq!(v.len(), 8);
        assert!((area(v) - expected).abs() < 1e-6);
    }
    Ok(())
}

#[test]
fn moving_ink_anchor_uses_child_ticks_and_pre_scale_baseline_pixels() -> Result<(), &'static str> {
    let (anchor, motion) = PlateMotion::ink_anchor(&[(0, [3., 4.]), (10, [18., -6.])]).ok_or("track")?;
    let mut ink = synthetic_plate();
    ink.size = [20., 10.];
    ink.center = [13. - anchor[0], 4. - anchor[1]];
    ink.scale = [2., 1.];
    ink.position = [60., 30.];
    ink.motions.push(motion.ok_or("motion")?);
    let mut viewport = synthetic_plate();
    viewport.size = [200., 100.];
    viewport.center = [100., 50.];
    viewport.inner = Some((5, Box::new(ink)));
    let mut ticks = vec![];
    viewport.times(0, &mut ticks).ok_or("times")?;
    assert_eq!(ticks, [5, 15]);
    assert_eq!(viewport.local_corners(5).ok_or("start")?[0], [60., 25.]);
    assert_eq!(viewport.local_corners(10).ok_or("middle")?[0], [45., 30.]);
    assert_eq!(viewport.local_corners(15).ok_or("end")?[0], [30., 35.]);
    Ok(())
}

#[test]
fn matte_fill_and_group_alpha_sample_independently_before_nesting() {
    let mut plate = synthetic_plate();
    plate.opacity = 0.8;
    plate.motions.push(PlateMotion { opacity: vec![(0, 0.), (20, 1.)], fill_opacity: vec![(0, 1.), (10, 0.5), (20, 0.)], ..Default::default() });
    let mut viewport = synthetic_plate();
    viewport.opacity = 0.5;
    viewport.inner = Some((5, Box::new(plate)));
    let mut ticks = vec![];
    assert_eq!(viewport.times(0, &mut ticks), Some(()));
    assert!(ticks.contains(&15));
    assert_eq!(viewport.alpha(5), Some(0.));
    assert_eq!(viewport.alpha(15), Some(0.1));
    assert_eq!(viewport.alpha(25), Some(0.));
}
#[test]
fn retry_replaces_active_motion_and_keeps_unsafe_transitions_stored() {
    let quad = |x: f64| [[x, 0.], [x + 10., 0.], [x + 10., 10.], [x, 10.]].map(|[x, y]| [x, y, 0., 0., 0., 0.]).to_vec();
    let receiver = Mask { mode: "add", inverted: false, opacity: 1., feather: 0., expansion: 0., edges: vec![], keys: vec![(0, quad(0.))] };
    let mut original = Mask { mode: "subtract", keys: vec![(0, quad(2.)), (30, quad(2.))], ..receiver.clone() };
    let evaluated = Mask { keys: vec![(0, quad(2.)), (10, quad(4.)), (20, quad(60.)), (30, quad(2.))], ..original.clone() };
    assert_eq!(recover_plate(&receiver, &mut original, &evaluated), "matte_retry_motion_recovered");
    assert_eq!(original.keys, [(0, quad(2.)), (10, quad(4.)), (20, quad(2.)), (30, quad(2.))]);
    let mut held = Mask { mode: "subtract", keys: vec![(0, quad(2.)), (30, quad(2.))], ..receiver.clone() };
    let distant = Mask { keys: vec![(0, quad(102.)), (10, quad(104.)), (30, quad(102.))], ..held.clone() };
    assert_eq!(recover_plate(&receiver, &mut held, &distant), "matte_rebase_estimated");
    assert_eq!(held.keys[1], (10, quad(4.)));
    let mut unsafe_plate = evaluated;
    unsafe_plate.edges.push((10, [0.; 3]));
    assert_eq!(recover_plate(&receiver, &mut original, &unsafe_plate), "matte_retry_alpha");
}

#[test]
fn retry_bounds_follow_motion_and_alpha() {
    let rect = |x: f64| vec![[x, 0., 0., 0., 0., 0.], [x + 5., 0., 0., 0., 0., 0.], [x + 5., 5., 0., 0., 0., 0.], [x, 5., 0., 0., 0., 0.]];
    let receiver = Mask { mode: "add", inverted: false, opacity: 1., feather: 0., expansion: 0., keys: vec![(0, rect(0.))], edges: vec![] };
    let plate =
        Mask { mode: "subtract", keys: vec![(0, rect(-10.)), (10, rect(10.))], edges: vec![(0, [1., 0., 0.]), (10, [0.; 3])], ..receiver.clone() };
    let tag = |t| retry_bounds(&receiver, std::slice::from_ref(&plate), t);
    assert_eq!(tag(0), Some("rect_retry_mid_bounds_disjoint"));
    assert_eq!(tag(5), Some("rect_retry_mid_bounds_overlap"));
    assert_eq!(tag(10), Some("rect_retry_mid_hidden"));
}

#[test]
fn grouped_matte_scales_around_moving_anchor_before_layer_placement() -> Result<(), &'static str> {
    let mut plate = synthetic_plate();
    plate.center = [40., 50.];
    plate.size = [20., 10.];
    plate.motions.push(PlateMotion {
        local_position: [10., 5.],
        group: vec![(0, [0., 0.]), (10, [20., 0.])],
        transform: Some(PlateTransform {
            anchor: vec![(0, [0., 1.]), (5, [2., 3.])],
            scale: vec![(0, [100., 100.]), (10, [-100., 50.])],
            rotation: 0.,
        }),
        ..Default::default()
    });
    let mut times = vec![];
    plate.times(12, &mut times).ok_or("times")?;
    assert!(times.contains(&17) && times.contains(&22));
    let corner = |time| plate.vertices([0.; 2], [100., 10.], [1.; 2], 0., time).map(|v| [v[2][0], v[2][1]]);
    assert_eq!(corner(0), Some([150., 64.]));
    assert_eq!(corner(5), Some([140., 60.25]));
    assert_eq!(corner(10), Some([132., 58.5]));
    Ok(())
}

#[test]
fn paired_groups_preserve_local_motion_and_plate_clocks() -> Result<(), &'static str> {
    let mut plate = synthetic_plate();
    plate.additional.push(([60., 10.], [15., 20.]));
    plate.motions = vec![
        PlateMotion::default(),
        PlateMotion { opacity: vec![(0, 0.), (20, 1.)], group: vec![(0, [0., 0.]), (20, [20., 10.])], ..Default::default() },
    ];
    plate.visible = Some((2, 18));
    plate.positions = vec![(0, [90., 20.]), (10, [70., 10.])];
    for mode in ["intersect", "subtract"] {
        let parts = Rectangle::pair_groups(plate.clone(), plate.clone(), mode)?;
        assert_eq!(parts.iter().filter_map(|p| p.pair_mode).collect::<Vec<_>>(), ["subtractpair", "pairadd", "pairmatte", mode]);
        assert_eq!(parts[1].positions, plate.positions);
        assert_eq!(parts[1].local_corners(10).ok_or("corners")?[0], [-5., 20.]);
        assert_eq!(parts[1].alpha(10), Some(0.5));
        assert_eq!(parts[0].alpha(10), Some(1.));
        assert_eq!(parts[3].alpha(18), Some(0.));
    }
    plate.opacity = 0.5;
    assert_eq!(plate.clone().split_groups().err(), Some("matte_split_opacity"));
    plate.opacity = 1.;
    plate.additional.resize(MAX_CHILD_PLATES, ([1.; 2], [0.; 2]));
    assert_eq!(plate.split_groups().err(), Some("matte_split_limit"));
    let mut keys = vec![(0, 0), (2, 1), (4, 1), (6, 1), (8, 2)];
    compact_holds(&mut keys);
    assert_eq!(keys, [(0, 0), (2, 1), (6, 1), (8, 2)]);
    Ok(())
}
#[test]
fn held_geometry_does_not_discard_opacity_changes() {
    let mut keys = vec![(0, (1, 0)), (1, (1, 1)), (2, (1, 0)), (3, (1, 0)), (4, (1, 0))];
    compact_holds(&mut keys);
    assert_eq!(keys, [(0, (1, 0)), (1, (1, 1)), (2, (1, 0)), (4, (1, 0))]);
}

#[test]
fn nested_viewport_accumulates_child_delays() {
    let mut outer = synthetic_plate();
    let mut middle = synthetic_plate();
    let mut inner = synthetic_plate();
    inner.opacities = vec![(0, 0.), (10, 1.)];
    middle.inner = Some((5, Box::new(inner)));
    outer.inner = Some((10, Box::new(middle)));
    let mut times = vec![];
    assert_eq!(outer.times(0, &mut times), Some(()));
    assert!(times.contains(&15) && times.contains(&25));
    assert_eq!(outer.alpha(20), Some(0.5));
}
#[test]
fn nested_union_samples_the_selected_child() {
    let mut plate = synthetic_plate();
    let mut first = synthetic_plate();
    first.position = [50., 30.];
    plate.inner = Some((10, Box::new(first)));
    let mut second = synthetic_plate();
    second.positions = vec![(0, [0., 30.]), (10, [20., 30.])];
    second.opacities = vec![(0, 0.), (10, 1.)];
    plate.siblings.push(second);
    assert_eq!(plate.alpha(15), Some(1.));
    assert!(plate.local_corners(15).is_some_and(|p| p[2] == [50., 30.]));
    plate.part = 1;
    assert_eq!(plate.alpha(15), Some(0.5));
    assert!(plate.local_corners(15).is_some_and(|p| p[2] == [10., 30.]));
    let path = vec![
        craft_aep::PathVertex { position: [10., 0.], in_handle: [8., 0.], out_handle: [15., 2.] },
        craft_aep::PathVertex { position: [30., 0.], in_handle: [30., 0.], out_handle: [30., 0.] },
        craft_aep::PathVertex { position: [30., 12.], in_handle: [30., 12.], out_handle: [30., 12.] },
    ];
    plate.siblings[0].motions.push(PlateMotion { path, ..Default::default() });
    plate.scale = [2., 0.5];
    let draw = |p: &Rectangle| p.vertices([0.; 2], [0.; 2], [1.; 2], 0., 15);
    assert!(draw(&plate).is_some_and(|v| v.len() == 3 && v[0] == [-60., 0., -4., 0., 10., 1.]));
    plate.siblings[0].motions[0].path[0].in_handle = [-11., 0.];
    assert!(draw(&plate).is_none());
}
#[test]
fn matte_corners_follow_relative_position_and_scale() {
    let rect = Rectangle {
        pair_mode: None,
        failure: None,
        motions: vec![],
        part: 0,
        additional: vec![],
        omitted: vec![],
        parent: None,
        inner: None,
        siblings: vec![],
        visible: None,
        center: [0., 0.],
        size: [100., 60.],
        scale: [1., 1.],
        rotation: 0.,
        opacity: 1.,
        inverted: false,
        position: [0., 0.],
        positions: vec![],
        rotations: vec![],
        scales: vec![],
        opacities: vec![],
    };
    let motion = PlateMotion {
        sizes: vec![(0, [0., 40.]), (10, [80., 40.])],
        group: vec![(0, [0., 0.]), (10, [20., 0.])],
        opacity: vec![(0, 0.), (10, 1.)],
        ..Default::default()
    };
    let mut plates = rect;
    plates.part = 1;
    plates.motions = vec![PlateMotion::default(), motion];
    assert!(plates.local_corners(5).is_some_and(|p| p[0] == [-10., -20.] && p[2] == [30., 20.]));
    assert_eq!(plates.alpha(5), Some(0.5));
    plates.part = 0;
    assert_eq!(plates.alpha(5), Some(1.));
    assert!(plates.local_corners(5).is_some_and(|p| p[0] == [-50., -30.]));
    let rect = plates;
    let pts = rect.vertices([50., 20.], [100., 50.], [2., 3.], 0., 0);
    assert!(pts.is_some_and(|p| p[0][..2] == [0., 0.] && p[2][..2] == [50., 20.]));
    assert!(rect.vertices([0.; 2], [0.; 2], [0., 1.], 0., 0).is_none());
    let path = vec![
        craft_aep::PathVertex { position: [12., 6.], in_handle: [8., 0.], out_handle: [16., 12.] },
        craft_aep::PathVertex { position: [36., 6.], in_handle: [36., 6.], out_handle: [36., 6.] },
        craft_aep::PathVertex { position: [12., 30.], in_handle: [12., 30.], out_handle: [12., 30.] },
    ];
    let group = vec![(0, [0.; 2]), (10, [12., 6.])];
    let curve = Rectangle { motions: vec![PlateMotion { path, group, ..Default::default() }], ..rect };
    let pts = curve.vertices([50., 20.], [100., 50.], [2., 3.], 0., 0);
    assert!(pts.is_some_and(|v| v[0] == [31., 12., -2., -2., 2., 2.]));
    let pts = curve.vertices([50., 20.], [100., 50.], [2., 3.], 0., 5);
    assert!(pts.is_some_and(|v| v.len() == 3 && v[0] == [34., 13., -2., -2., 2., 2.] && v[1] == [46., 13., 0., 0., 0., 0.]));
    let moving = Rectangle { motions: vec![], scales: vec![(0, [1., 1.]), (100, [3., -3.])], rotations: vec![(0, 0.), (100, 180.)], ..curve };
    let pts = moving.vertices([0.; 2], [0.; 2], [1.; 2], 0., 50);
    assert!(pts.is_some_and(|v| (v[0][0] + 30.).abs() < 1e-6 && (v[0][1] + 100.).abs() < 1e-6));
}
#[test]
fn trimmed_alpha_matte_preserves_opacity_curve_and_exclusive_out() -> Result<(), Reason> {
    let mut h = CompHeader::parse(&[0; 184]).ok_or(Reason::Graph)?;
    h.time_base = craft_aep::TimeBase { timescale: 100, frame_duration: 4 };
    let d = Rational { num: 1, den: 1 };
    let receiver = Layer {
        masks: vec![],
        matte_loss: vec![],
        literal: Default::default(),
        composition: 1,
        alignment: 1,
        positions: vec![],
        rotations: vec![],
        opacities: vec![],
        id: 2,
        position: [0.; 2],
        opacity: 100.,
        rotation: 0.,
        scale: 100.,
        keys: vec![],
        content: Content::Rectangle { size: [100., 80.], fill: [1.; 4], stroke: [0.; 4], width: 0. },
    };
    let mut rect = Rectangle {
        pair_mode: None,
        failure: None,
        motions: vec![],
        part: 0,
        additional: vec![],
        omitted: vec![],
        parent: None,
        inner: None,
        siblings: vec![],
        visible: Some((20, 81)),
        center: [0., 0.],
        size: [100., 60.],
        scale: [1., 1.],
        rotation: 0.,
        opacity: 1.,
        inverted: false,
        position: [0.; 2],
        positions: vec![(0, [0.; 2]), (100, [100., 0.])],
        rotations: vec![],
        scales: vec![],
        opacities: vec![(0, 0.), (100, 1.)],
    };
    let m = rect.project(&receiver, &h, d, &mut "").ok_or(Reason::Matte)?;
    assert_eq!(m.mode, "intersect");
    for (time, alpha) in [(0, 0.), (19, 0.), (20, 0.2), (50, 0.5), (80, 0.8), (81, 0.), (99, 0.)] {
        assert!((m.sample_edges(time).0 - alpha).abs() < 1e-9);
    }
    assert!(m.keys.iter().any(|(t, p)| *t == 20 && p[0][0] == -30.));
    rect.inverted = true;
    rect.visible = Some((0, 1));
    rect.opacities.clear();
    let m = rect.project(&receiver, &h, d, &mut "").ok_or(Reason::Matte)?;
    assert_eq!(m.mode, "subtract");
    assert_eq!(m.sample_edges(0).0, 1.);
    assert_eq!(m.sample_edges(1).0, 0.);
    // The inverse of a matted child differs from two subtract operations.
    // Preserve both clocks and the immediate adjacency of the two masks.
    let mut a = synthetic_plate();
    a.pair_mode = Some("subtractpair");
    a.position = [50., 30.];
    a.opacity = 0.75;
    let mut b = synthetic_plate();
    b.pair_mode = Some("intersect");
    b.position = [70., 30.];
    b.opacities = vec![(0, 0.), (100, 1.)];
    let mut group = synthetic_plate();
    group.inverted = true;
    group.inner = Some((0, Box::new(a)));
    group.siblings.push(b);
    group.additional.push((group.size, group.center));
    let masks = group.project_all(&receiver, &h, d).ok_or(Reason::Matte)?;
    assert_eq!(masks.iter().map(|m| m.mode).collect::<Vec<_>>(), ["subtractpair", "intersect"]);
    assert_eq!(masks[0].sample_edges(50).0, 0.75);
    assert!((masks[1].sample_edges(50).0 - 0.5).abs() < 1e-9);
    group.siblings[0].pair_mode = Some("subtract");
    let masks = group.project_all(&receiver, &h, d).ok_or(Reason::Matte)?;
    assert_eq!(masks.iter().map(|m| m.mode).collect::<Vec<_>>(), ["subtractpair", "subtract"]);
    group.inverted = false;
    assert!(group.project_all(&receiver, &h, d).is_none());
    Ok(())
}
#[test]
fn single_plate_precomp_uses_child_bounds_and_outer_scale() -> Result<(), Reason> {
    let Some(dir) = craft_testkit::corpus::pinned(Some("CRAFT_MOGRT_NATIVE"), include_str!("../../tests/it/native.tsv")) else { return Ok(()) };
    let data = std::fs::read(dir.join("Export4/Native27.mogrt")).map_err(|_| Reason::Graph)?;
    let report = crate::read(data.into(), &crate::Options::default()).map_err(|_| Reason::Graph)?;
    let Some(crate::Project::Aep { bytes, composition_hint, .. }) = report.template.project else { return Err(Reason::Graph) };
    let mut input = bytes.to_vec();
    let read = |input: &[u8]| {
        let f = craft_aep::parse(input).map_err(|_| Reason::Graph)?;
        let p = Project::new(&f).ok_or(Reason::Graph)?;
        let comp = p.all_items().into_iter().filter_map(|i| i.comp()).find(|c| c.name() == composition_hint).ok_or(Reason::Graph)?;
        let l = comp.layers().find(|l| l.header().is_some_and(|h| h.layer_type == LayerType::Av)).ok_or(Reason::Graph)?;
        let h = comp.header().ok_or(Reason::Graph)?;
        let duration = comp.duration_ratio().ok_or(Reason::Graph)?;
        let pid = l.header().ok_or(Reason::Graph)?.id;
        let parent = parent_frame(&p, &comp, &h, duration, 0, pid).ok_or(Reason::ParentProjection)?;
        assert_eq!(inherit(&parent, 0, [720., 450.]), [720., 450.]);
        assert_eq!(inherit(&parent, 149 * 1024, [720., 450.]), [840., 495.]);
        assert!(parent_frame(&p, &comp, &h, duration, pid, pid).is_none());
        assert_eq!(describe(&p, None, &h, MatteMode::Alpha, true), ["missing_source"]);
        let loss = describe(&p, Some(l), &h, MatteMode::Luma, true);
        assert!(loss.contains(&"precomp") && loss.contains(&"luma"));
        Ok::<_, Reason>(Rectangle::read(
            &p,
            &comp,
            l,
            &comp.header().ok_or(Reason::Graph)?,
            comp.duration_ratio().ok_or(Reason::Graph)?,
            MatteMode::Alpha,
            (true, &mut Trace::default()),
        ))
    };
    // The unmodified precomp contains both text and a filled rectangle.
    assert!(read(&input)?.is_none());
    let offset = {
        let f = craft_aep::parse(&input).map_err(|_| Reason::Graph)?;
        let p = Project::new(&f).ok_or(Reason::Graph)?;
        let l = p
            .all_items()
            .into_iter()
            .filter_map(|i| i.comp())
            .find_map(|c| c.layers().find(|l| l.header().is_some_and(|h| h.layer_type == LayerType::Text)))
            .ok_or(Reason::Graph)?;
        let shape = p
            .all_items()
            .into_iter()
            .filter_map(|i| i.comp())
            .find_map(|c| c.layers().find(|l| l.header().is_some_and(|h| h.layer_type == LayerType::Shape)))
            .ok_or(Reason::Graph)?;
        let h = p.all_items().into_iter().find_map(|v| v.comp()?.header()).ok_or(Reason::Graph)?;
        let mut stage = "";
        assert_eq!(
            plates(&p, shape, &h, (0, &mut stage, false), &mut Vec::new(), &mut Vec::new(), &mut Vec::new()),
            Some(([480., 180.], [0., 0.], 1.))
        );
        let mut groups = shape.shape_groups();
        let g = groups.first_mut().ok_or(Reason::Graph)?;
        g.position = craft_aep::Tracked { value: [110., -5.], source: ValueSource::Stored };
        let Some(craft_aep::ShapeDetail::RectPosition { position, .. }) = g.details.first_mut() else { return Err(Reason::Graph) };
        *position = craft_aep::Tracked { value: [-30., 19.], source: ValueSource::Stored };
        assert_eq!(translated_bounds(&groups), Some(([480., 180.], [80., 14.], 1.)));
        groups[0].position.source = ValueSource::Keyframed;
        assert!(translated_bounds(&groups).is_none());
        let body = l.chunk().child(b"ldta").ok_or(Reason::Graph)?.bytes().ok_or(Reason::Graph)?;
        body.as_ptr() as usize - input.as_ptr() as usize
    };
    // Only the eye switch on the in-memory text layer changes.
    input[offset + 39] &= !1;
    let mut plate = read(&input)?.ok_or(Reason::Matte)?;
    let orientation = {
        let file = craft_aep::parse(&input).map_err(|_| Reason::Graph)?;
        let project = Project::new(&file).ok_or(Reason::Graph)?;
        let comp = project.all_items().into_iter().filter_map(|i| i.comp()).find(|c| c.name() == composition_hint).ok_or(Reason::Graph)?;
        let layer = comp.layers().next().ok_or(Reason::Graph)?;
        let body = layer.chunk().child(b"ldta").ok_or(Reason::Graph)?.bytes().ok_or(Reason::Graph)?;
        body.as_ptr() as usize - input.as_ptr() as usize + 38
    };
    input[orientation] |= 0x40;
    let oriented = read(&input)?.ok_or(Reason::Matte)?;
    assert!(oriented.omitted.contains(&"matte_orientation"));
    assert!(oriented.omitted.contains(&"approximate_matte_bounds"));
    assert!(!plate.omitted.contains(&"matte_orientation"));
    assert_eq!(oriented.scales, plate.scales);
    for (t, corner) in [(0, [720., 450.]), (149 * 1024, [840., 495.])] {
        let pos = sample(&plate.positions, plate.position, t, pair);
        let points = plate.vertices([0.; 2], pos, [1.; 2], 0., t).ok_or(Reason::Graph)?;
        assert_eq!(points[0][..2], corner);
        assert_eq!(plate.alpha(t), Some(1.));
    }
    // Composite alpha on the shifted child clock. A partially offscreen
    // axis-aligned rectangle clips to its precomp's border before scaling.
    plate.opacity = 0.5;
    let (delay, child) = plate.inner.as_mut().ok_or(Reason::Matte)?;
    *delay = 10;
    child.opacities = vec![(0, 0.), (100, 1.)];
    child.positions = vec![(0, [100., 540.])];
    assert_eq!(plate.alpha(60), Some(0.25));
    let points = plate.local_corners(60).ok_or(Reason::Matte)?;
    assert_eq!(points[0][0], plate.center[0] - plate.size[0] * 0.5);
    assert_eq!(points[1][0] - points[0][0], 340.);
    let (_, child) = plate.inner.as_mut().ok_or(Reason::Matte)?;
    child.rotation = 45.;
    let polygon = plate.local_polygon(60).ok_or(Reason::Matte)?;
    let left = plate.center[0] - plate.size[0] * 0.5;
    assert!(polygon.iter().all(|p| p[0] >= left));
    assert_eq!(polygon.iter().filter(|p| p[0] == left).count(), 2);
    Ok(())
}
#[test]
fn missing_source_diagnostic_survives_partial_text_projection() -> Result<(), Reason> {
    let Some(dir) = craft_testkit::corpus::pinned(Some("CRAFT_MOGRT_NATIVE"), include_str!("../../tests/it/native.tsv")) else { return Ok(()) };
    let data = std::fs::read(dir.join("Export4/Native27.mogrt")).map_err(|_| Reason::Graph)?;
    let mut report = crate::read(data.into(), &crate::Options::default()).map_err(|_| Reason::Graph)?;
    let Some(crate::Project::Aep { bytes, composition_hint, .. }) = &mut report.template.project else { return Err(Reason::Graph) };
    let offset = {
        let f = craft_aep::parse(bytes).map_err(|_| Reason::Graph)?;
        let p = Project::new(&f).ok_or(Reason::Graph)?;
        let c = p.all_items().into_iter().filter_map(|i| i.comp()).find(|c| c.name() == *composition_hint).ok_or(Reason::Graph)?;
        let layer = c.layers().next().ok_or(Reason::Graph)?;
        let body = layer.chunk().child(b"ldta").ok_or(Reason::Graph)?.bytes().ok_or(Reason::Graph)?;
        body.as_ptr() as usize - bytes.as_ptr() as usize
    };
    // Activate alpha on the topmost layer, with no explicit matte ID.
    std::sync::Arc::make_mut(bytes)[offset + 107] = 1;
    let c = super::text_tracks(&report).ok_or(Reason::Graph)?;
    let layer = c.layers.first().ok_or(Reason::Graph)?;
    assert!(layer.omitted_matte());
    assert_eq!(layer.matte_omissions(), ["missing_source"]);
    Ok(())
}
#[test]
fn disabled_shadow_does_not_block_plate_geometry() -> Result<(), Reason> {
    let Some(dir) = craft_testkit::corpus::pinned(Some("CRAFT_MOGRT"), include_str!("../../tests/it/local.tsv")) else { return Ok(()) };
    let data = std::fs::read(dir.join("01-lower-third.mogrt")).map_err(|_| Reason::Graph)?;
    let report = crate::read(data.into(), &crate::Options::default()).map_err(|_| Reason::Graph)?;
    let Some(crate::Project::Aep { bytes, .. }) = report.template.project else { return Err(Reason::Graph) };
    let mut input = bytes.to_vec();
    let inspect = |input: &[u8]| {
        let f = craft_aep::parse(input).map_err(|_| Reason::Graph)?;
        let p = Project::new(&f).ok_or(Reason::Graph)?;
        let l = p.all_items().into_iter().filter_map(|i| i.comp()).find_map(|c| c.layers().find(|l| !l.effects().is_empty())).ok_or(Reason::Graph)?;
        let body = l.chunk().child(b"ldta").ok_or(Reason::Graph)?.bytes().ok_or(Reason::Graph)?;
        Ok::<_, Reason>((active_effects(l), body.as_ptr() as usize - input.as_ptr() as usize))
    };
    let (enabled, start) = inspect(&input)?;
    assert!(enabled);
    // Disable effects in a memory-only copy of the original T1 layer header.
    input[start + 39] &= !4;
    assert!(!inspect(&input)?.0);
    Ok(())
}

#[test]
fn multiple_opaque_plates_form_a_union_or_its_complement() -> Result<(), Reason> {
    use craft_aep::{Body, Chunk};
    fn duplicate(c: &mut Chunk<'static>) -> bool {
        let Body::List { children, .. } = &mut c.body else { return false };
        let i = children.windows(2).position(|w| {
            w[0].is(b"tdmn") && w[0].bytes().is_some_and(|b| b.split(|&v| v == 0).next() == Some(&b"ADBE Vector Group"[..])) && w[1].is_list(b"tdgp")
        });
        if let Some(i) = i {
            children.extend_from_within(i..i + 2);
            // Add an unmodeled group property to the copy. Its name and
            // interpretation must not escape the omission boundary.
            let Some(Chunk { body: Body::List { children: parts, .. }, .. }) = children.last_mut() else { return false };
            let extra = vec![Chunk::data(*b"tdmn", b"Unmodeled\0".to_vec()), Chunk::list(*b"tdgp", Vec::new())];
            let at = parts.windows(2).position(|w| w[0].is(b"tdmn") && w[0].bytes().is_some_and(|b| b.starts_with(b"ADBE Vector Transform Group")));
            if let Some(index) = at {
                if let Body::List { children, .. } = &mut parts[index + 1].body {
                    children.extend(extra);
                }
            } else {
                parts.push(Chunk::data(*b"tdmn", b"ADBE Vector Transform Group\0".to_vec()));
                parts.push(Chunk::list(*b"tdgp", extra));
            }
            true
        } else {
            children.iter_mut().any(duplicate)
        }
    }
    let Some(dir) = craft_testkit::corpus::pinned(Some("CRAFT_MOGRT_NATIVE"), include_str!("../../tests/it/native.tsv")) else { return Ok(()) };
    let data = std::fs::read(dir.join("Export4/Native27.mogrt")).map_err(|_| Reason::Graph)?;
    let report = crate::read(data.into(), &crate::Options::default()).map_err(|_| Reason::Graph)?;
    let Some(crate::Project::Aep { bytes, .. }) = &report.template.project else { return Err(Reason::Graph) };
    let mut f = craft_aep::parse(bytes).map_err(|_| Reason::Graph)?.into_owned();
    assert!(f.chunks.iter_mut().any(duplicate));
    let p = Project::new(&f).ok_or(Reason::Graph)?;
    let comp = p
        .all_items()
        .into_iter()
        .filter_map(|i| i.comp())
        .find(|c| c.layers().any(|l| l.header().is_some_and(|h| h.layer_type == LayerType::Shape)))
        .ok_or(Reason::Graph)?;
    let plate = comp.layers().find(|l| l.header().is_some_and(|h| h.layer_type == LayerType::Shape)).ok_or(Reason::Graph)?;
    let h = comp.header().ok_or(Reason::Graph)?;
    let duration = comp.duration_ratio().ok_or(Reason::Graph)?;
    let mut m = Rectangle::read(&p, &comp, plate, &h, duration, MatteMode::Alpha, (true, &mut Trace::default())).ok_or(Reason::Matte)?;
    assert_eq!(m.additional.len(), 1);
    assert_eq!(m.omitted, ["approximate_matte_bounds", "group_transform"]);
    m.additional[0].1[0] += 100.;
    let mut tracks = super::text_tracks(&report).ok_or(Reason::Graph)?;
    let l = tracks.layers.first_mut().ok_or(Reason::Graph)?;
    let parts = m.project_all(l, &h, duration).ok_or(Reason::Matte)?;
    assert_eq!(parts.len(), 2);
    m.omitted.push("matte_active_effect");
    assert!(!m.unresolved_static_effect(&parts));
    l.positions.clear();
    l.keys.clear();
    let mut stationary = m.project_all(l, &h, duration).ok_or(Reason::Matte)?;
    assert!(m.unresolved_static_effect(&stationary));
    stationary[1].edges = vec![(0, [1., 0., 0.]), (100, [0., 0., 0.])];
    assert!(!m.unresolved_static_effect(&stationary));
    stationary[1].edges.clear();
    m.omitted.pop();
    assert!(!m.unresolved_static_effect(&stationary));
    assert!(parts.iter().all(|mask| mask.mode == "add"));
    m.motions[0].opacity = vec![(0, 0.), (100, 1.)];
    assert_eq!(m.alpha(50), Some(0.5));
    m.part = 1;
    assert_eq!(m.alpha(50), Some(1.));
    m.part = 0;
    m.motions[0].opacity.clear();
    assert_ne!(parts[0].keys[0].1, parts[1].keys[0].1);
    l.masks = vec![parts[0].clone()];
    assert_eq!(m.projection_limit(l), Some("matte_receiver_masks"));
    l.literal.fx_channels.insert("vector_plate");
    assert_eq!(m.projection_limit(l), None);
    l.masks = parts;
    assert_eq!(m.projection_limit(l), Some("matte_receiver_masks"));
    l.literal.fx_channels.remove("vector_plate");
    assert!(m.project_all(l, &h, duration).is_none());
    m.inverted = true;
    assert!(m.project_all(l, &h, duration).ok_or(Reason::Matte)?.iter().all(|mask| mask.mode == "subtract"));
    m.opacity = 0.5;
    assert_eq!(m.projection_limit(l), Some("matte_group_opacity"));
    assert!(m.project_all(l, &h, duration).is_none());
    Ok(())
}

#[test]
fn rectangle_size_expression_preserves_authored_times_and_flags_unsupported_calls() -> Result<(), Reason> {
    use craft_aep::{Body, Chunk};
    // The same in-memory expression flag variation as the Native27 parent tests.
    fn expression(children: &mut [Chunk<'static>], name: &[u8], body: &[u8]) -> Option<()> {
        for i in 0..children.len() {
            if children[i].is(b"tdmn") && children[i].bytes()?.split(|v| *v == 0).next() == Some(name) {
                let node = children[i + 1..].iter_mut().find(|n| n.is_list(b"tdbs"))?;
                let Body::List { children: pieces, .. } = &mut node.body else { return None };
                let h = pieces.iter_mut().find(|n| n.is(b"tdb4"))?;
                let Body::Data(data) = &mut h.body else { return None };
                *data.to_mut().get_mut(120)? = 1;
                pieces.push(Chunk::data(*b"Utf8", body.to_vec()));
                return Some(());
            }
            if expression(children[i].children_mut(), name, body).is_some() {
                return Some(());
            }
        }
        None
    }
    let Some(dir) = craft_testkit::corpus::pinned(Some("CRAFT_MOGRT_NATIVE"), include_str!("../../tests/it/native.tsv")) else { return Ok(()) };
    let data = std::fs::read(dir.join("Export4/Native27.mogrt")).map_err(|_| Reason::Graph)?;
    let report = crate::read(data.into(), &crate::Options::default()).map_err(|_| Reason::Graph)?;
    let Some(crate::Project::Aep { bytes, .. }) = &report.template.project else { return Err(Reason::Graph) };
    for (expr, motion) in [
        ("linear(time,0,2,[480,180],[120,60])", true),
        ("var w=linear(time,0,2,480,120); [w,linear(time,0,2,180,60)]", true),
        ("unsupportedCall()", false),
    ] {
        let mut f = craft_aep::parse(bytes).map_err(|_| Reason::Graph)?.into_owned();
        expression(&mut f.chunks, b"ADBE Vector Rect Size", expr.as_bytes()).ok_or(Reason::Graph)?;
        let p = Project::new(&f).ok_or(Reason::Graph)?;
        let comp = p
            .all_items()
            .into_iter()
            .filter_map(|i| i.comp())
            .find(|c| c.layers().any(|l| l.header().is_some_and(|h| h.layer_type == LayerType::Shape)))
            .ok_or(Reason::Graph)?;
        let layer = comp.layers().find(|l| l.header().is_some_and(|h| h.layer_type == LayerType::Shape)).ok_or(Reason::Graph)?;
        let h = comp.header().ok_or(Reason::Graph)?;
        let plate =
            Rectangle::read(&p, &comp, layer, &h, comp.duration_ratio().ok_or(Reason::Graph)?, MatteMode::Alpha, (true, &mut Trace::default()))
                .ok_or(Reason::Matte)?;
        assert_eq!(plate.local_corners(0).ok_or(Reason::Graph)?[0], [-240., -90.]);
        let pt = plate.local_corners(30720).ok_or(Reason::Graph)?[0];
        if motion {
            assert_eq!(pt, [-150., -60.]);
            assert!(plate.omitted.is_empty());
        } else {
            assert_eq!(pt, [-240., -90.]);
            assert!(plate.omitted.contains(&"size_expression"));
            assert!(plate.omitted.contains(&"approximate_matte_bounds"));
        }
    }
    let mut f = craft_aep::parse(bytes).map_err(|_| Reason::Graph)?.into_owned();
    fn attach_to_precomp(c: &mut Chunk<'static>) -> bool {
        if c.child(b"ldta").and_then(|h| h.bytes()).is_some_and(|b| b.get(131) == Some(&0)) {
            return expression(c.children_mut(), b"ADBE Scale", b"[thisLayer.sourceRectAtTime().width,100]").is_some();
        }
        c.children_mut().iter_mut().any(attach_to_precomp)
    }
    assert!(f.chunks.iter_mut().any(attach_to_precomp));
    let p = Project::new(&f).ok_or(Reason::Graph)?;
    let comp = p
        .all_items()
        .into_iter()
        .filter_map(|i| i.comp())
        .find(|c| c.layers().any(|l| l.header().is_some_and(|h| h.layer_type == LayerType::Av)))
        .ok_or(Reason::Graph)?;
    let pid = comp.layers().next().and_then(|l| l.header()).ok_or(Reason::Graph)?.id;
    let parent = parent_frame(&p, &comp, &comp.header().ok_or(Reason::Graph)?, comp.duration_ratio().ok_or(Reason::Graph)?, 0, pid)
        .ok_or(Reason::ParentProjection)?;
    let tags = parent_tags(&parent).ok_or(Reason::Matte)?;
    assert!(tags.contains(&"matte_parent_scale") && tags.contains(&"matte_parent_text"));
    assert!(tags.contains(&"scale_text") && tags.contains(&"approximate_matte_bounds"), "{tags:?}");
    assert_eq!(inherit(&parent, 149 * 1024, [720., 450.]), [840., 495.]);
    Ok(())
}
