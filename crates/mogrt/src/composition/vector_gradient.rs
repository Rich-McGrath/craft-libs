use super::super::{
    Layer, controllers,
    literal::{GradientStops, VectorGradient},
};
use craft_aep::{CompHeader, GradientType, Project, PropNode, ShapeDetail, ShapeGroup, ShapeItem, ValueSource};

type View<'a> = (bool, [f64; 2], [f64; 2], &'a [(f64, [f32; 4])]);
impl Layer {
    /// Radial flag, layer-local pixel endpoints and encoded straight RGBA stops. Empty stops indicate unknown colors.
    pub fn vector_gradient(&self) -> Option<View<'_>> {
        let (radial, start, end, stops, ..) = self.literal.vector_gradient.as_ref()?;
        Some((*radial, *start, *end, stops))
    }
    /// Authored transparency stops in gradient coordinates, independent of RGB.
    pub fn vector_alpha_stops(&self) -> &[(f64, f32)] {
        self.literal.vector_gradient.as_ref().map_or(&[], |g| g.6.as_slice())
    }
    /// Availability of authored color records for this specific shape.
    pub fn vector_gradient_status(&self) -> Option<&'static str> {
        self.literal.vector_gradient.as_ref().map(|g| g.5)
    }
    /// Whether the layer has a known static gradient fill and group opacity.
    pub fn vector_gradient_opacity_known(&self) -> bool {
        self.literal.vector_gradient.is_some() && !self.literal.fx_channels.contains("gradient_unresolved_coverage")
    }
    /// Gradient fill opacity, separate from layer and stroke opacity. Unknown coverage is transparent.
    pub fn vector_gradient_opacity(&self) -> f64 {
        self.literal.vector_gradient.as_ref().map_or(1., |g| g.4)
    }
}

// aep-format.md §3.9, fixtures 480/481. Only a proven absent color record
// selects the default ramp. Never replace stored, driven or invalid records.
fn default_stops(status: &str) -> GradientStops {
    if status == "gradient_default" { vec![(0., [1.; 4]), (1., [0., 0., 0., 1.])] } else { vec![] }
}

#[test]
fn absent_gradient_matches_encoded_samples_only() {
    let ramp = default_stops("gradient_default");
    assert_eq!(ramp, [(0., [1.; 4]), (1., [0., 0., 0., 1.])]);
    for (t, sample) in [(0.25, 0.75), (0.5, 0.5), (0.75, 0.25)] {
        assert_eq!(ramp[0].1[0] * (1. - t) + ramp[1].1[0] * t, sample);
    }
    for tag in ["gradient_stored", "gradient_unknown", "gradient_driven", "gradient_malformed", "gradient_duplicate"] {
        assert!(default_stops(tag).is_empty());
    }
}

// A direct Shape.path reference copies vertices in group-local coordinates.
// Evaluate its authored samples on the source clock and apply only the
// destination group position. No expression chains or secondary clocks.
pub(super) fn linked_keys<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: craft_aep::Layer<'f, 'a>,
    h: &CompHeader,
    target: craft_aep::Property<'f, 'a>,
    offset: [f64; 2],
    preview: bool,
    literal: &mut super::super::literal::Inspection,
) -> Result<(super::ContourKeys, [f64; 2]), &'static str> {
    let body = target.expression().filter(|s| s.len() <= 4096).ok_or("gradient_link_body")?;
    let (group, delay) = controllers::linked_path(p, layer, h, &body)?;
    let Some(PropNode::Other(oms)) = group.get("ADBE Vector Shape") else {
        return Err("gradient_link_path");
    };
    let prop = oms.child_list(b"tdbs").and_then(craft_aep::Property::from_chunk).ok_or("gradient_link_path")?;
    if prop.expression_enabled() == Some(true) {
        return Err("gradient_link_chain");
    }
    let keys = oms.child_list(b"omks").ok_or("gradient_link_keys")?;
    let paths = keys
        .children()
        .filter(|n| n.is_list(b"shap"))
        .take(257)
        .map(craft_aep::ShapePath::from_chunk)
        .collect::<Option<Vec<_>>>()
        .ok_or("gradient_link_keys")?;
    if !(1..=256).contains(&paths.len()) {
        return Err("gradient_link_count");
    }
    let frames = if prop.is_animated() {
        super::vector_frames(prop, h.time_base.timescale, paths.len(), literal).map_err(|_| "gradient_link_frames")?
    } else {
        vec![(0, false)]
    };
    let (mut contours, extent) = super::vector_keys(&paths, frames, delay, offset).map_err(|_| "gradient_link_vertices")?;
    if prop.is_animated() {
        super::ease_contours(&mut contours, prop, delay, h.time_base.frame_duration, preview, literal);
    }
    Ok((contours, extent))
}

pub(super) fn path_hints(prop: craft_aep::Property<'_, '_>, tags: &mut std::collections::BTreeSet<&'static str>) {
    let Some(raw) = prop.chunk().child(b"Utf8").and_then(|node| node.bytes()).filter(|data| data.len() <= 4096) else {
        return;
    };
    let Ok(body) = std::str::from_utf8(raw) else {
        return;
    };
    // Hints describe likely dependencies only, never execute an expression.
    for (token, tag) in [
        ("createPath(", "gradient_path_create"),
        ("content(", "gradient_path_content"),
        ("layer(", "gradient_path_layer"),
        ("comp(", "gradient_path_comp"),
        (".path", "gradient_path_link"),
        ("points(", "gradient_path_points"),
        ("effect(", "gradient_path_control"),
        ("valueAtTime(", "gradient_path_sample"),
        ("time", "gradient_path_clock"),
    ] {
        if body.contains(token) {
            tags.insert(tag);
        }
    }
}

fn endpoints(a: [f64; 2], b: [f64; 2], offset: [f64; 2]) -> Option<([f64; 2], [f64; 2])> {
    let shift = |[x, y]: [f64; 2]| [x + offset[0], y + offset[1]];
    let (a, b) = (shift(a), shift(b));
    (a.iter().chain(&b).all(|x| x.abs() <= 100_000.) && (a[0] - b[0]).hypot(a[1] - b[1]) > 1e-3).then_some((a, b))
}

// aep-format.md §3.9, fixtures 454/455 and 463/464. Shape paint
// opacity is a percentage, unlike the normalized transform samples.
pub(in crate::composition) fn paint_percent(values: &[f64]) -> Option<f64> {
    let [n] = values else {
        return None;
    };
    (0.0..=100.).contains(n).then_some(n / 100.)
}

#[test]
fn paint_percent_includes_small_nonzero_values() {
    assert_eq!(paint_percent(&[50.]), Some(0.5));
    assert_eq!(paint_percent(&[1.]), Some(0.01));
    assert_eq!(paint_percent(&[0.]), Some(0.));
    assert!(paint_percent(&[200.]).is_none());
    assert!(paint_percent(&[1., 0.]).is_none());
}

fn static_opacity(keys: &[(i32, f64)]) -> Option<f64> {
    let opacity = keys.first()?.1;
    ((0.0..=1.).contains(&opacity) && keys.iter().all(|k| k.1 == opacity)).then_some(opacity)
}

#[test]
fn gradient_opacity_distinguishes_hidden_from_missing_or_dynamic() {
    assert_eq!(static_opacity(&[(0, 0.)]), Some(0.));
    assert_eq!(static_opacity(&[(0, 0.2), (3, 0.2)]), Some(0.2));
    assert!(static_opacity(&[(0, 0.2), (3, 1.)]).is_none());
    assert!(static_opacity(&[(0, f64::NAN)]).is_none());
    assert!(static_opacity(&[]).is_none());
}

pub(in crate::composition) fn read<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: craft_aep::Layer<'f, 'a>,
    h: &CompHeader,
    g: &ShapeGroup,
    owner: craft_aep::PropGroup<'f, 'a>,
    index: usize,
    tags: &mut std::collections::BTreeSet<&'static str>,
) -> Result<VectorGradient, &'static str> {
    let Some(PropNode::Group(props)) = owner.find(&["ADBE Vectors Group", "ADBE Vector Graphic - G-Fill"]) else {
        return Err("gradient_properties");
    };
    let status = craft_aep::gradient_status(props);
    tags.insert(status);
    let Some(ShapeItem::GradientFill { start, end, .. }) = g.items.get(index) else { return Err("gradient_endpoints") };
    // Omitted start/end are documented by fixtures 332 and 481. Present
    // unreadable nodes must never be given the omitted defaults.
    let point = |v: Option<craft_aep::Tracked<[f64; 2]>>, name: &str, default| match v {
        Some(v) => Ok(v),
        None if props.get(name).is_none() && matches!(status, "gradient_default" | "gradient_stored" | "gradient_driven") => {
            Ok(craft_aep::Tracked { value: default, source: ValueSource::Default })
        }
        _ => Err("gradient_endpoints"),
    };
    let a = point(*start, "ADBE Vector Grad Start Pt", [0., 0.])?;
    let b = point(*end, "ADBE Vector Grad End Pt", [100., 0.])?;
    let Some(ShapeDetail::Gradient { gradient_type, highlight_length, .. }) =
        g.details.iter().find(|d| matches!(d, ShapeDetail::Gradient { item_index, .. } if *item_index == index))
    else {
        return Err("gradient_type");
    };
    let fixed = |s| matches!(s, ValueSource::Stored | ValueSource::Default);
    if ![gradient_type.source, a.source, b.source, g.position.source].into_iter().all(fixed) {
        return Err("gradient_dynamic");
    }
    let radial = match gradient_type.value {
        GradientType::Linear => false,
        GradientType::Radial => true,
        _ => return Err("gradient_type"),
    };
    if radial && highlight_length.as_ref().is_some_and(|x| !fixed(x.source) || x.value != 0.) {
        return Err("gradient_highlight");
    }
    for name in ["ADBE Vector Grad Start Pt", "ADBE Vector Grad End Pt", "ADBE Vector Grad Type", "ADBE Vector Grad HiLite Length"] {
        if matches!(props.get(name), Some(PropNode::Property(prop)) if prop.expression_enabled() == Some(true) || prop.is_animated()) {
            return Err("gradient_dynamic");
        }
    }
    let (a, b) = endpoints(a.value, b.value, g.position.value).ok_or("gradient_extent")?;
    let mut alpha = |node: Option<PropNode<'f, 'a>>| match node {
        Some(PropNode::Property(prop)) => {
            let mut diagnostics = vec![];
            let keys = controllers::group_opacity(p, layer, h, prop, 0, &mut diagnostics).or_else(|| {
                if prop.expression_enabled() != Some(true) {
                    return None;
                }
                controllers::vector_opacity(p, layer, h, prop, &mut diagnostics).or_else(|| {
                    let scalar = controllers::linked_scalar(p, layer, h, &prop.expression()?)?;
                    Some(vec![(0, (scalar / 100.).clamp(0., 1.))])
                })
            });
            if keys.is_none() {
                tags.extend(diagnostics);
                tags.insert(if prop.expression_enabled() == Some(true) {
                    "gradient_opacity_expression"
                } else if prop.is_animated() {
                    "gradient_opacity_motion"
                } else {
                    "gradient_opacity_static"
                });
            }
            keys.as_deref().and_then(static_opacity)
        }
        None => Some(1.),
        _ => None,
    };
    let fill = match props.get("ADBE Vector Fill Opacity") {
        Some(PropNode::Property(prop)) if !prop.is_animated() && prop.expression_enabled() != Some(true) => {
            prop.static_value().as_deref().and_then(paint_percent)
        }
        other => alpha(other),
    };
    let mut group = Some(1.);
    if let Some(transform) = owner.get("ADBE Vector Transform Group") {
        let PropNode::Group(transform) = transform else {
            return Err("gradient_transform");
        };
        if matches!(transform.get("ADBE Vector Position"), Some(PropNode::Property(pos)) if pos.expression_enabled() == Some(true) || pos.is_animated())
        {
            return Err("gradient_dynamic");
        }
        group = alpha(transform.get("ADBE Vector Group Opacity"));
    }
    if fill == Some(0.) || group == Some(0.) {
        return Err("gradient_hidden");
    }
    let opacity = if let (Some(a), Some(b)) = (fill, group) {
        a * b
    } else {
        tags.insert("gradient_unresolved_coverage");
        if fill.is_none() {
            tags.insert("gradient_fill_unknown");
        }
        if group.is_none() {
            tags.insert("gradient_group_unknown");
        }
        0.
    };
    tags.insert("gradient_geometry");
    tags.insert(if radial { "gradient_radial" } else { "gradient_linear" });
    let (colors, alpha) = if status == "gradient_stored" {
        match craft_aep::gradient_channels(props) {
            Ok(channels) => {
                tags.insert("gradient_channels_verified");
                channels
            }
            // Only the partial shape projection uses this reader. Never
            // assign authored control indices to sampled midpoint segments.
            Err("gradient_midpoint") => match craft_aep::gradient_preview_channels(props) {
                Ok(channels) => {
                    tags.insert("gradient_midpoint_preview");
                    channels
                }
                Err(code) => {
                    tags.insert(code);
                    (vec![], vec![])
                }
            },
            Err(code) => {
                tags.insert(code);
                (vec![], vec![])
            }
        }
    } else {
        (default_stops(status), vec![])
    };
    Ok((radial, a, b, colors, opacity, status, alpha))
}

#[test]
fn translate_gradient_with_path_once_and_reject_degenerate_axes() {
    assert_eq!(endpoints([1., -2.], [0., 0.], [8., 5.]), Some(([9., 3.], [8., 5.])));
    assert!(endpoints([1.; 2], [1.; 2], [0.; 2]).is_none());
    assert!(endpoints([f64::NAN; 2], [1.; 2], [0.; 2]).is_none());
}
