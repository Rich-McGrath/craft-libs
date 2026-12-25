#[path = "color.rs"]
pub(super) mod color;
use super::{Content, Layer, Reason as R, Shadow};
use craft_aep::{BlendMode, CompHeader, Justification, LayerType, ParamValue as V, Project, PropNode, Rational, ShapeItem, ValueSource};

fn rgba([a, r, g, b]: [f64; 4]) -> Option<[f32; 4]> {
    let c = [r, g, b, a];
    c.iter().all(|v| (0.0..=1.).contains(v)).then(|| c.map(|v| v as f32))
}

fn solid_rect(width: u32, height: u32, argb: [f32; 4]) -> Option<Content> {
    if !(1..=16384).contains(&width) || !(1..=16384).contains(&height) || argb[0] <= 0. {
        return None;
    }
    Some(Content::Rectangle { size: [width.into(), height.into()], fill: rgba(argb.map(f64::from))?, stroke: [0.; 4], width: 0. })
}

// masks::read decodes normalized paths using the canvas. Solids use
// source dimensions and a centered origin. Only vertices translate.
fn solid_path(path: &mut [[f64; 6]], canvas: [f64; 2], size: [f64; 2]) -> Result<(), R> {
    for axis in 0..2 {
        if canvas[axis] <= 0. || size[axis] <= 0. {
            return Err(R::Mask);
        }
        let ratio = size[axis] / canvas[axis];
        for v in path.iter_mut() {
            v[axis] = v[axis] * ratio - size[axis] * 0.5;
            v[axis + 2] *= ratio;
            v[axis + 4] *= ratio;
            if !v.iter().all(|x| x.is_finite() && x.abs() <= 100_000.) {
                return Err(R::Mask);
            }
        }
    }
    Ok(())
}

// Only typed embedded solid sources can supply background colors.
fn solid<'f, 'a>(p: &Project<'f, 'a>, layer: craft_aep::Layer<'f, 'a>) -> Result<Content, R> {
    let source = p.layer_source(&layer).and_then(|s| s.footage()).filter(|s| s.is_solid).ok_or(R::Source)?;
    let info = layer.header().ok_or(R::LayerHeader)?;
    if info.is_auto_oriented() {
        return Err(R::Transform);
    }
    if info.is_effects_enabled() {
        let effects = layer.effects();
        // Use the same budget as color::project. Controllers can supply
        // the colors, but do not themselves change pixels.
        if effects.len() > 128
            || effects.iter().any(|fx| match fx.enabled() {
                Some(false) => false,
                Some(true) => !matches!(
                    fx.match_name(),
                    "ADBE Fill"
                        | "ADBE Tint"
                        | "ADBE Ramp"
                        | "ADBE Color Control"
                        | "ADBE Slider Control"
                        | "ADBE Checkbox Control"
                        | "ADBE Point Control"
                        | "ADBE Angle Control"
                ),
                None => true,
            })
        {
            return Err(R::Effect);
        }
    }
    solid_rect(source.width, source.height, source.solid_argb.ok_or(R::Source)?).ok_or(R::Source)
}

fn shadow(project: &Project<'_, '_>, fx: &craft_aep::Effect<'_, '_>) -> Option<Shadow> {
    if fx.match_name() != "ADBE Drop Shadow" || !fx.enabled()? {
        return None;
    }
    let params = project.effect_params(fx);
    if params.iter().any(|p| p.is_animated()) {
        return None;
    }
    let param = |name: &str| params.iter().find(|p| p.match_name == name)?.value();
    let number = |name: &str| match param(name)? {
        V::Number(n) if n.is_finite() => Some(n),
        _ => None,
    };
    let V::Argb(c) = param("ADBE Drop Shadow-0001")? else { return None };
    let V::Bool(only) = param("ADBE Drop Shadow-0006")? else { return None };
    let opacity = number("ADBE Drop Shadow-0002")? / 255. * 100.;
    let direction = number("ADBE Drop Shadow-0003")?;
    let distance = number("ADBE Drop Shadow-0004")?;
    let softness = number("ADBE Drop Shadow-0005")?;
    if !(0.0..=100.).contains(&opacity) || direction.abs() > 360. || !(0.0..=1000.).contains(&distance) || !(0.0..=1000.).contains(&softness) {
        return None;
    }
    Some(Shadow { color: rgba(c)?, opacity, only, direction, distance, softness, motion: Default::default() })
}

// T1 identifies the four scalar parameters. Keep a single enabled shadow
// in partial mode only when every participating record is fully typed.
fn projected_shadow(project: &Project<'_, '_>, fx: &[craft_aep::Effect<'_, '_>], delay: i32, clock: u32) -> Option<Shadow> {
    let mut matching = fx.iter().filter(|e| e.match_name() == "ADBE Drop Shadow" && e.enabled() == Some(true));
    let e = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    let params = project.effect_params(e);
    if params.iter().any(|p| p.stored().is_some_and(|s| s.expression().is_some())) {
        return None;
    }
    let param = |name: &str| {
        let mut it = params.iter().filter(|p| p.match_name == name);
        let first = it.next()?;
        it.next().is_none().then_some(first)
    };
    let V::Argb(c) = param("ADBE Drop Shadow-0001")?.value()? else { return None };
    let V::Bool(only) = param("ADBE Drop Shadow-0006")?.value()? else { return None };
    let mut motion: [Vec<(i32, f64)>; 4] = Default::default();
    let mut values = [0.; 4];
    for (i, keys) in motion.iter_mut().enumerate() {
        let field = param(&format!("ADBE Drop Shadow-000{}", i + 2))?;
        let convert = |v: f64| match i {
            0 if (0.0..=255.).contains(&v) => Some(v * 100. / 255.),
            1 if v.abs() <= 360. => Some(v),
            2 | 3 if (0.0..=1000.).contains(&v) => Some(v),
            _ => None,
        };
        values[i] = if field.is_animated() {
            let p = field.stored()?;
            if p.time_scale() != Some(clock) || p.dims() != Some(1) {
                return None;
            }
            *keys = super::curves::keys(p, |v| convert(*v.first()?))?;
            for key in keys.iter_mut() {
                key.0 = key.0.checked_add(delay)?;
            }
            keys.first()?.1
        } else {
            let V::Number(v) = field.value()? else { return None };
            convert(v)?
        };
    }
    let [opacity, direction, distance, softness] = values;
    Some(Shadow { color: rgba(c)?, opacity, only, direction, distance, softness, motion })
}

pub(super) fn rectangle(layer: &craft_aep::Layer<'_, '_>) -> Option<Content> {
    let groups = layer.shape_groups();
    let [group] = groups.as_slice() else { return None };
    let (size, paint) = match group.items.as_slice() {
        [ShapeItem::Rect { size: Some(size), .. }, paint @ ..] => (size, paint),
        _ => return None,
    };
    if group.position.value != [0., 0.] || !size.value.iter().all(|v| (0.01..=16384.).contains(v)) {
        return None;
    }
    for detail in &group.details {
        if !matches!(detail,craft_aep::ShapeDetail::RectPosition{position,..} if position.value==[0.,0.]) {
            return None;
        }
    }
    let (fill, stroke, width) = match paint {
        // T4 has a stroke item but omits default paint values.
        [ShapeItem::Stroke { stroke, .. }, ShapeItem::Fill { color, .. }] => (
            rgba(color.as_ref().map_or([1., 1., 0., 0.], |c| c.value))?,
            rgba(stroke.color.as_ref().map_or([1.; 4], |c| c.value))?,
            stroke.width.as_ref().map_or(2., |w| w.value),
        ),
        // Native27 has an explicit fill and no stroke item.
        [ShapeItem::Fill { color: Some(color), .. }] if color.source == ValueSource::Stored => (rgba(color.value)?, [0.; 4], 0.),
        _ => return None,
    };
    if !(0.0..=1000.).contains(&width) {
        return None;
    }
    Some(Content::Rectangle { size: size.value, fill, stroke, width })
}

pub(super) fn linear_keys<T>(
    layer: craft_aep::Layer<'_, '_>,
    source: ValueSource,
    name: &str,
    convert: impl Fn(&[f64]) -> Option<T>,
) -> Option<Vec<(i32, T)>> {
    if source != ValueSource::Keyframed {
        return Some(vec![]);
    }
    let PropNode::Property(p) = layer.properties()?.find(&["ADBE Transform Group", name])? else { return None };
    super::curves::keys(p, convert)
}

// Use only two explicit scalar followers with a common clock. A static
// main channel on its own is never evidence of separated dimensions.
pub(super) fn position_count(layer: craft_aep::Layer<'_, '_>, clock: u32, pos: &mut super::formula::Motion) -> usize {
    if !pos.is_empty() {
        return 1;
    }
    let axis = |name| {
        let PropNode::Property(p) = layer.properties()?.find(&["ADBE Transform Group", name])? else { return None };
        if p.dims() != Some(1) || p.expression_enabled() == Some(true) {
            return None;
        }
        if p.is_animated() {
            if p.time_scale() != Some(clock) || clock == 0 {
                return None;
            }
            Some((super::curves::keys(p, |v| v.first().copied())?, 1))
        } else {
            let n = *p.static_value()?.first()?;
            (n.abs() <= 100_000.).then(|| (vec![(0, n)], 0))
        }
    };
    let (Some((x, i)), Some((y, j))) = (axis("ADBE Position_0"), axis("ADBE Position_1")) else { return 0 };
    if i + j == 0 {
        return 0;
    }
    let Some(track) = join_positions(&x, &y) else { return 0 };
    *pos = track;
    i + j
}

pub(super) fn join_positions(x: &[(i32, f64)], y: &[(i32, f64)]) -> Option<super::formula::Motion> {
    let mut times = x.iter().chain(y).map(|k| k.0).collect::<Vec<_>>();
    times.sort_unstable();
    times.dedup();
    if x.is_empty() || y.is_empty() || times.len() > 512 {
        return None;
    }
    let sample = |a: &[(i32, f64)], t: i32| {
        let i = a.partition_point(|k| k.0 < t);
        match (a[..i].last(), a.get(i)) {
            (Some((u, m)), Some((v, n))) => m + (n - m) * (f64::from(t) - f64::from(*u)) / (f64::from(*v) - f64::from(*u)),
            (Some(k), _) | (_, Some(k)) => k.1,
            _ => 0.,
        }
    };
    Some(times.into_iter().map(|t| (t, [sample(x, t), sample(y, t)])).collect())
}

pub(super) struct Axes {
    pub width: Option<f64>,
    pub widths: Vec<(i32, f64)>,
    pub keys: Vec<(i32, f64)>,
}
// Expression keys are already in composition time. Apply only after
// counting and shifting the authored local channels.
pub(super) fn expression_axes(scan: &super::literal::Inspection, mut axes: Axes) -> Axes {
    let Some((_, first)) = scan.scale.first() else { return axes };
    axes.width = scan.scale.iter().any(|(_, p)| p[0] != p[1]).then_some(first[0]);
    axes.widths.clear();
    axes.keys.clear();
    for &(tick, [x, y]) in &scan.scale {
        if axes.width.is_some() {
            axes.widths.push((tick, x));
        }
        axes.keys.push((tick, y));
    }
    axes
}

pub(super) fn axes(layer: craft_aep::Layer<'_, '_>, tr: &craft_aep::Transform, partial: bool) -> Result<Axes, R> {
    let source = tr.scale_percent.source;
    if source == ValueSource::Unreadable {
        return Err(R::ScaleUnreadable);
    }
    let [x, y, _] = tr.scale_percent.value;
    let valid = |v: f64| v.abs() <= 1000. && (partial || v >= 0.);
    if !valid(x) || !valid(y) {
        return Err(R::ScaleInvalid);
    }
    let pairs = linear_keys(layer, source, "ADBE Scale", |v| Some([*v.first()? * 100., *v.get(1)? * 100.])).ok_or(R::ScaleKeys)?;
    if pairs.iter().any(|(_, a)| !valid(a[0]) || !valid(a[1])) {
        return Err(R::ScaleKeys);
    }
    let independent = x != y || pairs.iter().any(|(_, a)| a[0] != a[1]);
    if independent && !partial {
        return Err(R::ScaleNonuniform);
    }
    let widths = if independent { pairs.iter().map(|(t, a)| (*t, a[0])).collect() } else { vec![] };
    Ok(Axes { width: independent.then_some(x), widths, keys: pairs.into_iter().map(|(t, a)| (t, a[1])).collect() })
}

pub(super) fn check(layer: craft_aep::Layer<'_, '_>, duration: Rational, clock: u32, partial: bool) -> Result<super::graph::timing::Window, R> {
    let info = layer.header().ok_or(R::LayerHeader)?;
    if info.is_guide() || !info.is_enabled() {
        return Err(R::Composite);
    }
    if !partial && layer.track_matte().is_some() {
        return Err(R::Matte);
    }
    if info.stretch_den == 0 || u32::try_from(info.stretch).ok() != Some(info.stretch_den) {
        return Err(R::TimingStretch);
    }
    if info.is_three_d() {
        return Err(R::Layer3D);
    }
    if info.is_null_object() {
        return Err(R::NullLayer);
    }
    if info.is_adjustment() {
        return Err(R::Adjustment);
    }
    if info.blend_mode != BlendMode::Normal {
        return Err(R::LayerBlend);
    }
    if !partial && info.parent_id.is_some() {
        return Err(R::ParentLink);
    }

    super::graph::timing::Window::new(&info, duration, clock, partial)
}

pub(super) fn convert(
    project: &Project<'_, '_>,
    layer: craft_aep::Layer<'_, '_>,
    comp: &CompHeader,
    duration: Rational,
    partial: bool,
    dependent: bool,
) -> Result<Layer, R> {
    let window = check(layer, duration, comp.time_base.timescale, partial)?;
    let (mut masks, mask_curves) = super::masks::read(layer, comp, window.delay)?;
    let h = layer.header().ok_or(R::LayerHeader)?;
    let tr = layer.transform(comp.width.into(), comp.height.into()).ok_or(R::Transform)?;
    let plate = if partial && h.layer_type == LayerType::Av { Some(solid(project, layer)?) } else { None };
    let stored_plate_anchor = plate.is_some() && tr.anchor_fraction.source == ValueSource::Stored;
    let [x, y, _] = tr.position.value;
    let scale = tr.scale_percent.value[1];
    let rotation = tr.rotation_degrees.value;
    let opacity = tr.opacity_percent.value;
    let mut anchors = if tr.anchor_fraction.source == ValueSource::Default || stored_plate_anchor {
        vec![]
    } else if partial && h.layer_type == LayerType::Text && tr.anchor_fraction.source != ValueSource::Unreadable {
        linear_keys(layer, tr.anchor_fraction.source, "ADBE Anchor Point", |v| Some([*v.first()?, *v.get(1)?])).ok_or(R::TransformAnchor)?
    } else {
        return Err(R::TransformAnchor);
    };
    // Source anchors use fractions of the plate size. A native rectangle's
    // local origin is already at its center.
    let anchor = if let Some(Content::Rectangle { size: [w, h], .. }) = &plate {
        for (_, path) in masks.iter_mut().flat_map(|m| &mut m.keys) {
            solid_path(path, [f64::from(comp.width), f64::from(comp.height)], [*w, *h])?;
        }
        let [x, y, z] = tr.anchor_px(*w, *h);
        [x - w * 0.5, y - h * 0.5, z]
    } else {
        tr.text_anchor_px()
    };
    if !anchor.iter().all(|x| x.abs() <= 100_000.) || anchors.iter().any(|k| !k.1.iter().all(|x| x.abs() <= 100_000.)) {
        return Err(R::TransformAnchor);
    }
    if [tr.position.source, tr.rotation_degrees.source, tr.opacity_percent.source].contains(&ValueSource::Unreadable)
        || ![x, y, rotation].iter().all(|v| v.abs() <= 100_000.)
        || !(0.0..=100.).contains(&opacity)
    {
        return Err(R::Transform);
    }
    let mut literal = super::literal::scan(layer, true, partial, dependent, comp).ok_or_else(|| {
        if partial && !dependent && layer.source_text_property().is_some_and(|p| p.expression_enabled() == Some(true)) {
            return R::SourceTextExpression;
        }
        if partial
            && let Some(craft_aep::PropNode::Property(p)) = layer.properties().and_then(|g| g.find(&["ADBE Transform Group", "ADBE Position"]))
            && p.expression_enabled() == Some(true)
        {
            return R::PositionExpression;
        }
        R::Expression
    })?;
    if partial {
        super::controllers::apply(project, layer, comp, &mut literal, false);
    }
    let animated = literal.animated;
    literal.visible_time_range = window.visible;
    let rotation = literal.rotation.unwrap_or(rotation);
    let opacity = literal.opacity.unwrap_or(opacity);
    let Axes { width, mut widths, mut keys } = axes(layer, &tr, partial)?;
    let mut positions = linear_keys(layer, tr.position.source, "ADBE Position", |v| Some([*v.first()?, *v.get(1)?])).ok_or(R::Animation)?;
    let mut rotations = linear_keys(layer, tr.rotation_degrees.source, "ADBE Rotate Z", |v| v.first().copied()).ok_or(R::Animation)?;
    let mut opacities =
        linear_keys(layer, tr.opacity_percent.source, "ADBE Opacity", |v| v.first().filter(|x| (0.0..=1.).contains(*x)).map(|x| x * 100.))
            .ok_or(R::Animation)?;
    let position_channels = if partial && literal.position.is_empty() {
        position_count(layer, comp.time_base.timescale, &mut positions)
    } else {
        usize::from(!positions.is_empty())
    };
    let accounted =
        mask_curves + position_channels + [anchors.len(), keys.len(), rotations.len(), opacities.len()].iter().filter(|n| **n > 0).count();
    if animated != accounted {
        if !partial || animated < accounted || layer.source_text_property().is_some_and(|p| p.is_animated()) {
            return Err(R::Animation);
        }
        literal.skipped_animation = true;
    }
    super::graph::timing::shift(
        layer,
        comp.time_base.timescale,
        window.delay,
        &mut [&mut keys, &mut widths, &mut rotations, &mut opacities],
        &mut positions,
    )?;
    if !anchors.is_empty() {
        super::graph::timing::shift(layer, comp.time_base.timescale, window.delay, &mut [], &mut anchors)?;
    }
    let rotation = rotations.first().map_or(rotation, |k| k.1);
    let opacity = opacities.first().map_or(opacity, |k| k.1);
    let Axes { width, widths, keys } = expression_axes(&literal, Axes { width, widths, keys });
    literal.width = widths.first().map(|k| k.1).or(width);
    literal.width_keys = widths;
    let scale = keys.first().map_or(scale, |k| k.1);
    if !literal.opacity_keys.is_empty() {
        opacities = std::mem::take(&mut literal.opacity_keys);
    }
    if !literal.rotation_keys.is_empty() {
        rotations = std::mem::take(&mut literal.rotation_keys);
    }
    let mut position = positions.first().map_or([x, y], |k| k.1);
    if let Some(first) = literal.position.first() {
        position = first.1;
        if literal.position.len() > 1 {
            positions = std::mem::take(&mut literal.position);
        }
    }
    for (keys, start, rate, limit) in
        [(&mut rotations, rotation, literal.rotation_rate, -100_000.0..=100_000.0), (&mut opacities, opacity, literal.opacity_rate, 0.0..=100.0)]
    {
        if rate == 0. {
            continue;
        }
        if comp.display_start.is_none_or(|v| v.num != 0 || v.den <= 0) {
            return Err(R::Expression);
        }
        let ticks = i128::from(duration.num) * i128::from(comp.time_base.timescale);
        let den = i128::from(duration.den);
        if den <= 0 || ticks <= 0 || ticks % den != 0 || !keys.is_empty() {
            return Err(R::Expression);
        }
        let end = i32::try_from(ticks / den).map_err(|_| R::Expression)?;
        let last = start + rate * (f64::from(end) / f64::from(comp.time_base.timescale));
        if !limit.contains(&last) {
            return Err(R::Expression);
        }
        keys.extend([(0, start), (end, last)]);
    }
    let fx = layer.effects();
    let mut alignment = 1;
    let content = match h.layer_type {
        LayerType::Text => {
            let d = layer.text_document().ok_or(R::Text)?;
            if d.style_runs.len() != 1
                || d.text_box.is_some()
                || d.paragraphs.is_empty()
                || d.paragraphs.iter().any(|p| p.justification != d.paragraphs[0].justification)
                || !(1.0..=2048.).contains(&d.font_size)
                || d.text.len() > 65536
            {
                return Err(R::Text);
            }
            alignment = match d.paragraphs.first().ok_or(R::Text)?.justification {
                Justification::Left => 0,
                Justification::Center => 1,
                Justification::Right => 2,
                _ => return Err(R::Text),
            };
            let shadow = match fx.as_slice() {
                [e] if h.is_effects_enabled() && !literal.skipped_effects => shadow(project, e),
                _ if partial && h.is_effects_enabled() => projected_shadow(project, &fx, window.delay, comp.time_base.timescale),
                _ => None,
            };
            if !partial && !fx.is_empty() && shadow.is_none() {
                return Err(R::Effect);
            }
            literal.skipped_animation |= partial && !fx.is_empty() && (shadow.is_none() || fx.len() > 1);
            Content::Text { value: d.text, face: d.font.ok_or(R::Text)?, size: d.font_size, fill: rgba(d.fill_argb).ok_or(R::Text)?, shadow }
        }
        LayerType::Shape if fx.is_empty() => rectangle(&layer).ok_or(R::Shape)?,
        LayerType::Shape => return Err(R::Effect),
        LayerType::Av => plate.ok_or(R::LayerType)?,
        _ => return Err(R::LayerType),
    };
    let mut result = Layer {
        masks,
        matte_loss: vec![],
        literal,
        composition: 0,
        alignment,
        positions,
        rotations,
        opacities,
        id: h.id,
        position,
        opacity,
        rotation,
        scale,
        keys,
        content,
    };
    if !anchors.is_empty() || anchor[..2] != [0., 0.] {
        super::graph::anchor_text(&mut result, anchor, &anchors, comp.time_base, duration)?;
    }
    Ok(result)
}

#[cfg(test)]
mod position_tests {
    #[test]
    fn solid_masks_use_source_coordinates_and_relative_handles() {
        let mut path = [[0., 0., 4., 8., -4., -8.], [1920., 1080., 0., 0., 0., 0.]];
        assert!(super::solid_path(&mut path, [1920., 1080.], [960., 270.]).is_ok());
        assert_eq!(path, [[-480., -135., 2., 2., -2., -2.], [480., 135., 0., 0., 0., 0.]]);
        assert!(super::solid_path(&mut path, [0., 1080.], [960., 270.]).is_err());
    }
    #[test]
    fn solid_uses_stored_argb_and_real_source_dimensions() {
        use super::{Content, solid_rect};
        assert!(matches!(
            solid_rect(640, 360, [0.5, 0.1, 0.2, 0.3]),
            Some(Content::Rectangle { size: [640., 360.], fill: [0.1, 0.2, 0.3, 0.5], width: 0., .. })
        ));
        assert!(solid_rect(0, 10, [1.; 4]).is_none());
        assert!(solid_rect(640, 360, [f32::NAN; 4]).is_none());
        assert!(solid_rect(10, 10, [0.; 4]).is_none());
    }
    #[test]
    fn separated_axes_preserve_both_knots_and_hold_their_endpoints() {
        let x = [(20, 20.), (40, 80.)];
        let y = [(10, 0.), (30, 40.), (50, 20.)];
        assert_eq!(
            super::join_positions(&x, &y),
            Some(vec![(10, [20., 0.]), (20, [20., 20.]), (30, [50., 40.]), (40, [80., 30.]), (50, [80., 20.])])
        );
        assert!(super::join_positions(&x, &[]).is_none());
        let huge = (0..513).map(|i| (i, 1.)).collect::<Vec<_>>();
        assert!(super::join_positions(&x, &huge).is_none());
    }
}
