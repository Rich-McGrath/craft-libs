//! Composition-clock rectangle contours. Only combine linear translations
//! and size here. Parent placement remains part of the group offset.
use super::super::{Reason as R, controllers, curves, literal::Inspection, masks::Mask};
use craft_aep::{CompHeader, Layer, Project, PropGroup, PropNode};

type XY = [f64; 2];
type Track = Vec<(i32, XY)>;

pub(in crate::composition) fn diagnose<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &CompHeader,
    duration: craft_aep::Rational,
    preview: bool,
) -> std::collections::BTreeSet<&'static str> {
    let mut tags = std::collections::BTreeSet::new();
    tags.insert(if preview { "rect_preview_candidate" } else { "rect_preview_disabled" });
    if layer.track_matte().is_some() {
        tags.insert("rect_track_matte");
    }
    if !layer.mask_atoms().is_empty() {
        tags.insert("rect_masked");
    }
    let delay = match super::check(layer, duration, h.time_base.timescale, true) {
        Ok(w) => w.delay,
        Err(r) => {
            tags.insert("rect_layer_check");
            tags.insert(r.code());
            return tags;
        }
    };
    for index in 0..4 {
        let Some(owner) = super::group_at(layer, index) else { break };
        let Some(PropNode::Group(g)) = owner.get("ADBE Vectors Group") else {
            tags.insert("rect_missing_contents");
            continue;
        };
        if g.get("ADBE Vector Filter - Trim").is_some() {
            tags.insert("rect_trim");
        }
        if let Some(PropNode::Group(dashes)) = g.find(&["ADBE Vector Graphic - Stroke", "ADBE Vector Stroke Dashes"]) {
            tags.insert("rect_dashes");
            let entries = dashes.entries();
            if entries.is_empty() {
                tags.insert("rect_dash_defaults");
            }
            for e in entries.into_iter().take(16) {
                let name = e.match_name.as_str();
                let (stored, keys, driven) = if name.contains("Offset") {
                    ("rect_dash_phase", "rect_dash_phase_keys", "rect_dash_phase_expr")
                } else if name.contains("Gap") {
                    ("rect_dash_gap", "rect_dash_gap_keys", "rect_dash_gap_expr")
                } else if name.contains("Dash") {
                    ("rect_dash_length", "rect_dash_length_keys", "rect_dash_length_expr")
                } else {
                    tags.insert("rect_dash_other");
                    continue;
                };
                if let PropNode::Property(p) = e.node {
                    if p.static_value().is_some() {
                        tags.insert(stored);
                    }
                    if p.is_animated() {
                        tags.insert(keys);
                    }
                    if p.expression_enabled() == Some(true) {
                        tags.insert(driven);
                    }
                }
            }
        }
        let Some(PropNode::Group(rect)) = g.get("ADBE Vector Shape - Rect") else { continue };
        let Some(PropNode::Property(size)) = rect.get("ADBE Vector Rect Size") else {
            tags.insert("rect_absent_size");
            continue;
        };
        if size.expression_enabled() != Some(true) {
            tags.insert("rect_literal_size");
            continue;
        }
        if let Some(s) = size.expression().filter(|s| s.len() <= 4096) {
            controllers::vector_expr::trace_rect(p, layer, h, &s, &mut tags);
        }
        if let Some(raw) = size.static_value().filter(|v| v.len() >= 2) {
            let extent = [raw[0], raw[1]];
            if !small_artwork(extent, [h.width.into(), h.height.into()], 0.) {
                tags.insert("rect_large_carrier");
            }
            let ctx = Context { project: p, layer, h, delay };
            let mut fallback = vec![];
            if size.is_animated() {
                tags.insert("rect_size_keyed");
            } else if let Some(src) = size.expression().filter(|s| s.len() <= 4096) {
                let mut reasons = vec![];
                if controllers::vector_expr::matte_position(p, layer, h, &src, extent, &mut reasons).is_none() {
                    tags.extend(reasons);
                }
            }
            match ctx.track(Some(PropNode::Property(size)), extent, &mut fallback, "rect_fallback") {
                Ok(_) if !fallback.is_empty() => {
                    tags.insert("rect_size_fallback");
                }
                Ok(_) => {
                    tags.insert("rect_size_resolved");
                }
                Err(r) => {
                    tags.insert("rect_size_error");
                    tags.insert(r.code());
                }
            }
        }
    }
    tags
}

// Record supported language features even if the coverage limit later
// rejects the fallback. Never report identifiers or expression contents.
pub(super) fn hints(contents: PropGroup<'_, '_>, tags: &mut std::collections::BTreeSet<&'static str>) {
    for item in contents.entries().into_iter().filter(|v| v.match_name == "ADBE Vector Shape - Rect").take(16) {
        let PropNode::Group(rect) = item.node else { continue };
        let Some(PropNode::Property(size)) = rect.get("ADBE Vector Rect Size") else { continue };
        if size.is_animated() {
            tags.insert("rectangle_keyed_size");
        }
        if size.expression_enabled() != Some(true) {
            continue;
        }
        let Some(s) = size.expression().filter(|s| s.len() <= 4096) else { continue };
        for (token, tag) in [
            ("sourceRectAtTime", "rectangle_measure"),
            ("thisComp", "rectangle_comp"),
            ("effect(", "rectangle_control"),
            ("content(", "rectangle_content"),
            ("width", "rectangle_width"),
            ("height", "rectangle_height"),
            ("scale", "rectangle_scale"),
            ("value", "rectangle_value"),
            ("Math.", "rectangle_math"),
            ("ease", "rectangle_ease"),
            ("linear", "rectangle_linear"),
            ("time", "rectangle_time"),
            ("if", "rectangle_if"),
            ("layer(", "rectangle_layer"),
            ("comp(", "rectangle_external"),
            ("key(", "rectangle_key"),
            ("position", "rectangle_position"),
            ("sourceText", "rectangle_text"),
            ("parent", "rectangle_parent"),
            ("length(", "rectangle_length"),
            ("size", "rectangle_size"),
            ("toComp", "rectangle_tocomp"),
        ] {
            if s.contains(token) {
                tags.insert(tag);
            }
        }
    }
}

/// Do not route simple centered, static rectangles through contour preview.
pub(in crate::composition) fn animated(owner: PropGroup<'_, '_>) -> bool {
    let moving = |path: &[&str]| match owner.find(path) {
        Some(PropNode::Property(p)) => p.is_animated() || p.expression_enabled() == Some(true),
        _ => false,
    };
    moving(&["ADBE Vector Transform Group", "ADBE Vector Position"])
        || moving(&["ADBE Vector Transform Group", "ADBE Vector Group Opacity"])
        || moving(&["ADBE Vectors Group", "ADBE Vector Shape - Rect", "ADBE Vector Rect Size"])
        || moving(&["ADBE Vectors Group", "ADBE Vector Shape - Rect", "ADBE Vector Rect Position"])
}

struct Context<'p, 'f, 'a> {
    project: &'p Project<'f, 'a>,
    layer: Layer<'f, 'a>,
    h: &'p CompHeader,
    delay: i32,
}
impl<'f, 'a> Context<'_, 'f, 'a> {
    fn track(&self, node: Option<PropNode<'f, 'a>>, base: XY, fallback: &mut Vec<&'static str>, tag: &'static str) -> Result<Track, R> {
        let Some(node) = node else { return Ok(vec![]) };
        let PropNode::Property(prop) = node else { return Err(R::Shape) };
        let mut keys = vec![];
        if prop.is_animated() {
            if prop.time_scale() != Some(self.h.time_base.timescale) {
                return Err(R::Animation);
            }
            keys = curves::keys(prop, |v| Some([*v.first()?, *v.get(1)?])).ok_or(R::Animation)?;
            for (t, _) in &mut keys {
                *t = t.checked_add(self.delay).ok_or(R::Animation)?;
            }
        }
        if prop.expression_enabled() == Some(true) {
            if let Some(resolved) = controllers::shape_vector(self.project, self.layer, self.h, prop, base, self.delay, &keys)
                .or_else(|| controllers::vector_source(self.project, self.layer, self.h, prop, base, true))
                .or_else(|| {
                    // A static rectangle may link to a sibling with its own
                    // expression-driven scale. Resolve the bounded dependency
                    // graph before falling back to the stored rectangle.
                    if prop.is_animated() || !matches!(prop.dims(), Some(2 | 3)) {
                        return None;
                    }
                    let src = prop.expression()?;
                    controllers::vector_expr::matte_position(self.project, self.layer, self.h, &src, base, &mut vec![])
                })
            {
                keys = resolved;
            } else {
                if !base.iter().all(|v| v.abs() <= 100000.)
                    || (keys.is_empty() && !prop.static_value().is_some_and(|v| v.get(..2) == Some(base.as_slice())))
                {
                    return Err(R::Expression);
                }
                fallback.push(tag);
            }
        }
        Ok(keys)
    }
}

fn sample<const N: usize>(keys: &[(i32, [f64; N])], base: [f64; N], t: i32) -> [f64; N] {
    let i = keys.partition_point(|k| k.0 < t);
    match (keys[..i].last(), keys.get(i)) {
        (Some((a, x)), Some((b, y))) => {
            let f = (f64::from(t) - f64::from(*a)) / (f64::from(*b) - f64::from(*a));
            std::array::from_fn(|i| x[i] + f * (y[i] - x[i]))
        }
        (Some(k), _) | (_, Some(k)) => k.1,
        _ => base,
    }
}

#[derive(Default)]
struct Rect {
    sizes: Track,
    positions: Track,
    groups: Track,
    opacity: Vec<(i32, [f64; 1])>,
}

// AEP format 456–461: group scale uses percentages, group rotation uses
// degrees. Group translation is already included in the flattened offset.
fn transform(mask: &mut Mask, motion: &Rect, base: XY, offset: XY, anchor: XY, scale: XY, angle: f64) -> Result<XY, R> {
    let (s, c) = angle.to_radians().sin_cos();
    let mut extent = [0f64; 2];
    for (time, vertices) in &mut mask.keys {
        let group = sample(&motion.groups, base, *time);
        let pivot: XY = std::array::from_fn(|i| offset[i] + anchor[i] + (group[i] - base[i]));
        let mut lo = [f64::INFINITY; 2];
        let mut hi = [f64::NEG_INFINITY; 2];
        for p in vertices {
            let x = (p[0] - pivot[0]) * scale[0] / 100.;
            let y = (p[1] - pivot[1]) * scale[1] / 100.;
            p[0] = pivot[0] + c * x - s * y;
            p[1] = pivot[1] + s * x + c * y;
            for i in 0..2 {
                if !p[i].is_finite() || p[i].abs() > 100000. {
                    return Err(R::Transform);
                }
                lo[i] = lo[i].min(p[i]);
                hi[i] = hi[i].max(p[i]);
            }
        }
        for i in 0..2 {
            extent[i] = extent[i].max(hi[i] - lo[i]);
        }
    }
    if extent.iter().any(|v| !(0.01..=16384.).contains(v)) {
        return Err(R::Shape);
    }
    Ok(extent)
}

#[test]
fn local_reflection_and_rotation_follow_group_pivot() -> Result<(), R> {
    let motion = Rect { groups: vec![(0, [40., 10.]), (30, [50., 20.])], ..Default::default() };
    let base = [40., 10.];
    let offset = [38., 10.];
    let (mut mask, _) = motion.project([[10., 20.], [2., 0.], offset, base])?;
    let size = transform(&mut mask, &motion, base, offset, [2., 0.], [-200., 50.], 90.)?;
    assert!((size[0] - 10.).abs() < 1e-6 && (size[1] - 20.).abs() < 1e-6);
    assert_eq!(mask.keys[0].1[0][..2], [45., 20.]);
    assert_eq!(mask.keys[1].1[0][..2], [55., 30.]);
    Ok(())
}

impl Rect {
    fn project(&self, [size, position, offset, base]: [XY; 4]) -> Result<(Mask, XY), R> {
        let mut times: Vec<_> =
            self.sizes.iter().chain(&self.positions).chain(&self.groups).map(|k| k.0).chain(self.opacity.iter().map(|k| k.0)).collect();
        if times.is_empty() {
            times.push(0);
        }
        times.sort_unstable();
        times.dedup();
        if times.len() > 512 {
            return Err(R::Animation);
        }
        let mut extent = [0.0_f64; 2];
        let mut keys = vec![];
        let mut edges = vec![];
        for t in times {
            let wh = sample(&self.sizes, size, t);
            let pos = sample(&self.positions, position, t);
            let group = sample(&self.groups, base, t);
            let mut center = [0.; 2];
            for i in 0..2 {
                center[i] = pos[i] + offset[i] + (group[i] - base[i]);
                if !(0.0..=16384.).contains(&wh[i]) || !center[i].is_finite() || center[i].abs() >= 80000. {
                    return Err(R::Shape);
                }
                extent[i] = extent[i].max(wh[i]);
            }
            let vertices =
                [[-1., -1.], [1., -1.], [1., 1.], [-1., 1.]].map(|[u, v]| [center[0] + u * wh[0] / 2., center[1] + v * wh[1] / 2., 0., 0., 0., 0.]);
            keys.push((t, vertices.to_vec()));
            if !self.opacity.is_empty() {
                let [a] = sample(&self.opacity, [1.], t);
                if !(0.0..=1.).contains(&a) {
                    return Err(R::Animation);
                }
                edges.push((t, [a, 0., 0.]));
            }
        }
        if extent.iter().any(|v| *v < 0.01) {
            return Err(R::Shape);
        }
        Ok((Mask { mode: "add", inverted: false, opacity: 1., feather: 0., expansion: 0., keys, edges }, extent))
    }
}

// Limit the worst-case footprint across all size samples, including the stroke.
fn small_artwork([x, y]: XY, [w, h]: XY, stroke: f64) -> bool {
    let (x, y) = (x + stroke, y + stroke);
    x > 0. && y > 0. && x <= w && y <= h && x * y <= w * h / 8.
}

fn thin_outline([x, y]: XY, [w, h]: XY, stroke: f64) -> bool {
    x > 0. && y > 0. && x <= 2. * w && y <= 2. * h && stroke > 0. && 2. * stroke * (x + y + 2. * stroke) <= w * h / 8.
}
#[test]
fn uncertain_coverage_rejects_wide_strokes_and_large_plates() {
    assert!(thin_outline([640., 360.], [640., 360.], 2.));
    assert!(!thin_outline([640., 360.], [640., 360.], 100.));
    assert!(small_artwork([80., 40.], [640., 360.], 2.));
    assert!(!small_artwork([80., 40.], [640., 360.], 150.));
    assert!(!small_artwork([640., 360.], [640., 360.], 0.));
    assert!(!small_artwork([f64::NAN, 1.], [640., 360.], 0.));
}

pub(super) fn project<'f, 'a>(
    (project, layer, h, delay): (&Project<'f, 'a>, Layer<'f, 'a>, &CompHeader, i32),
    owner: PropGroup<'f, 'a>,
    index: usize,
    [size, pos, offset]: [XY; 3],
    (stroke_width, outline_only): (f64, bool),
    literal: &mut Inspection,
) -> Result<(Mask, XY), R> {
    let ctx = Context { project, layer, h, delay };
    let Some(PropNode::Group(contents)) = owner.get("ADBE Vectors Group") else { return Err(R::Graph) };
    let Some(PropNode::Group(rect)) =
        contents.entries().into_iter().filter(|e| e.match_name == "ADBE Vector Shape - Rect").nth(index).map(|e| e.node)
    else {
        return Err(R::Graph);
    };
    let mut fallback = Vec::new();
    let mut motion = Rect {
        sizes: ctx.track(rect.get("ADBE Vector Rect Size"), size, &mut fallback, "vector_rect_stored_size")?,
        positions: ctx.track(rect.get("ADBE Vector Rect Position"), pos, &mut fallback, "vector_rect_stored_offset")?,
        ..Default::default()
    };
    let base = craft_aep::ShapeGroup::from_group(owner).ok_or(R::Graph)?.position.value;
    if let Some(PropNode::Group(tr)) = owner.get("ADBE Vector Transform Group") {
        motion.groups = ctx.track(tr.get("ADBE Vector Position"), base, &mut fallback, "vector_rect_stored_group")?;
        // The gradient reader already factors group coverage into its paint.
        if literal.vector_gradient.is_none()
            && let Some(PropNode::Property(alpha)) = tr.get("ADBE Vector Group Opacity")
        {
            let values = if alpha.expression_enabled() != Some(true) && !alpha.is_animated() {
                let raw = alpha.static_value().ok_or(R::Shape)?;
                vec![(0, super::vector_gradient::paint_percent(&raw).ok_or(R::Shape)?)]
            } else if let Some(keys) = controllers::group_opacity(project, layer, h, alpha, delay, &mut vec![]) {
                keys
            } else {
                fallback.push("vector_rect_stored_opacity");
                if alpha.is_animated() {
                    if alpha.time_scale() != Some(h.time_base.timescale) {
                        return Err(R::Animation);
                    }
                    let mut keys = curves::keys(alpha, super::vector_gradient::paint_percent).ok_or(R::Animation)?;
                    for (t, _) in &mut keys {
                        *t = t.checked_add(delay).ok_or(R::Animation)?;
                    }
                    keys
                } else {
                    let raw = alpha.static_value().ok_or(R::Shape)?;
                    vec![(0, super::vector_gradient::paint_percent(&raw).ok_or(R::Shape)?)]
                }
            };
            motion.opacity = values.into_iter().map(|(t, a)| (t, [a])).collect();
            literal.fx_channels.insert("vector_group_alpha");
        }
    }
    if literal.vector_gradient.is_some() && !motion.groups.is_empty() {
        return Err(R::Transform);
    }
    let (mut mask, mut extent) = motion.project([size, pos, offset, base])?;
    if let Some(PropNode::Group(tr)) = owner.get("ADBE Vector Transform Group") {
        let fixed = |name, default: XY| match tr.get(name) {
            None => Ok(default),
            Some(PropNode::Property(p)) if !p.is_animated() && p.expression_enabled() != Some(true) => {
                let v = p.static_value().ok_or(R::Transform)?;
                Ok([*v.first().ok_or(R::Transform)?, *v.get(1).ok_or(R::Transform)?])
            }
            _ => Err(R::Transform),
        };
        let scale = fixed("ADBE Vector Scale", [100.; 2])?;
        let angle = match tr.get("ADBE Vector Rotation") {
            None => 0.,
            Some(PropNode::Property(p)) if !p.is_animated() && p.expression_enabled() != Some(true) => {
                *p.static_value().ok_or(R::Transform)?.first().ok_or(R::Transform)?
            }
            _ => return Err(R::Transform),
        };
        if scale != [100.; 2] || angle != 0. {
            if scale.contains(&0.) || literal.vector_gradient.is_some() {
                return Err(R::Transform);
            }
            extent = transform(&mut mask, &motion, base, offset, fixed("ADBE Vector Anchor", [0.; 2])?, scale, angle)?;
            literal.fx_channels.insert("vector_rect_transform");
        }
    }
    if !fallback.is_empty() {
        let canvas = [h.width.into(), h.height.into()];
        // A stored expression input can be a full-frame carrier. Its
        // perimeter is thin, but the authored size is unknown, so it can
        // flash a spurious border when a small accent was intended.
        let edge_only = outline_only && !fallback.contains(&"vector_rect_stored_size") && thin_outline(extent, canvas, stroke_width);
        if literal.vector_gradient.is_some() || !(edge_only || small_artwork(extent, canvas, stroke_width)) {
            return Err(R::LayerLimit);
        }
        literal.fx_channels.extend(fallback);
        literal.fx_channels.insert("vector_rect_approximate");
        literal.skipped_animation = true;
    } else if let Some(PropNode::Property(size)) = rect.get("ADBE Vector Rect Size")
        && size.expression_enabled() == Some(true)
        && size.expression().is_some_and(|s| s.contains("sourceRectAtTime"))
    {
        // A text measurement describes the default string. Keep the
        // bounded-preview qualification through the stored-clock gate.
        literal.fx_channels.insert("vector_rect_measured");
        if small_artwork(extent, [h.width.into(), h.height.into()], stroke_width) {
            literal.fx_channels.insert("vector_rect_approximate");
        }
    }
    if mask.keys.len() > 1 {
        literal.fx_channels.extend(["vector_plate_motion", "vector_rect_motion"]);
    }
    Ok((mask, extent))
}

#[test]
fn rectangle_combines_group_and_local_clocks() -> Result<(), R> {
    let r = Rect {
        sizes: vec![(0, [0., 20.]), (20, [80., 20.])],
        groups: vec![(0, [10., 5.]), (20, [30., 5.])],
        positions: vec![(0, [5., 0.]), (20, [15., 0.])],
        opacity: vec![(0, [0.]), (10, [0.75]), (20, [1.])],
    };
    let (mask, size) = r.project([[0., 20.], [0.; 2], [100., 40.], [10., 5.]])?;
    assert_eq!(size, [80., 20.]);
    assert_eq!(mask.keys[1].1[0][..2], [100., 30.]);
    assert_eq!(mask.keys[1].1[2][..2], [140., 50.]);
    assert_eq!(mask.edges[1], (10, [0.75, 0., 0.]));
    assert!(Rect::default().project([[1., -5.], [0.; 2], [0.; 2], [0.; 2]]).is_err());
    Ok(())
}
