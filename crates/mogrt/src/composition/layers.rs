#[path = "color.rs"]
pub(super) mod color;
#[path = "vector_gradient.rs"]
pub(super) mod vector_gradient;
#[path = "vector_path.rs"]
mod vector_path;
#[path = "vector_rect.rs"]
pub(super) mod vector_rect;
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

impl Layer {
    /// Static Grid generator in top-left source pixels. Underlying input is transparent.
    pub fn grid(&self) -> Option<craft_aep::Grid> {
        self.literal.grid
    }
}

pub(super) fn grid_source<'f, 'a>(p: &Project<'f, 'a>, layer: craft_aep::Layer<'f, 'a>) -> Result<Option<craft_aep::Grid>, &'static str> {
    let info = layer.header().ok_or("grid_header")?;
    if !info.is_effects_enabled() {
        return Ok(None);
    }
    let effects = layer.effects();
    let Some(effect) = effects.iter().find(|e| e.match_name() == "ADBE Grid" && e.enabled() == Some(true)) else {
        return Ok(None);
    };
    let source = p.layer_source(&layer).and_then(|s| s.footage()).filter(|s| s.is_solid).ok_or("grid_source")?;
    let grid = craft_aep::project_grid(p, effect, [source.width.into(), source.height.into()], |field| {
        let text = field.stored()?.expression()?;
        let (_, target, _) = super::controllers::linked_color(p, layer, &text).ok()?;
        color::static_color(&target)
    })?;
    if effects.len() > 128 {
        return Err("grid_stack");
    }
    for other in effects.iter().filter(|e| e.enabled() != Some(false) && !std::ptr::eq(*e, effect)) {
        match other.match_name() {
            "ADBE Color Control"
            | "ADBE Slider Control"
            | "ADBE Checkbox Control"
            | "ADBE Point Control"
            | "ADBE Angle Control"
            | "ADBE Layer Control" => {}
            "ADBE Fill" | "ADBE Tint" => return Err("grid_stack_paint"),
            "ADBE Transform Group" | "ADBE Geometry2" => return Err("grid_stack_transform"),
            "ADBE Grid" => return Err("grid_stack_multiple"),
            // In partial mode retain only the underlying line generator.
            _ if other.enabled() == Some(true) => {}
            _ => return Err("grid_stack_other"),
        }
    }
    if layer.track_matte().is_some() || !layer.mask_atoms().is_empty() {
        return Err("grid_source_clipped");
    }
    if info.blend_mode != BlendMode::Normal {
        return Err("grid_blend");
    }
    if grid.border <= 0. || grid.rgba[3] <= 0. {
        return Err("grid_invisible");
    }
    Ok(Some(grid))
}

// Only typed embedded solid sources can supply background colors.
fn solid<'f, 'a>(p: &Project<'f, 'a>, layer: craft_aep::Layer<'f, 'a>) -> Result<(Content, Option<craft_aep::Grid>), R> {
    let source = p.layer_source(&layer).and_then(|s| s.footage()).filter(|s| s.is_solid).ok_or(R::Source)?;
    let info = layer.header().ok_or(R::LayerHeader)?;
    if info.is_auto_oriented() {
        return Err(R::Transform);
    }
    if let Some(grid) = grid_source(p, layer).map_err(|_| R::Effect)? {
        let mut plate = solid_rect(source.width, source.height, [1.; 4]).ok_or(R::Source)?;
        if let Content::Rectangle { fill, .. } = &mut plate {
            *fill = [0.; 4];
        }
        return Ok((plate, Some(grid)));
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
    Ok((solid_rect(source.width, source.height, source.solid_argb.ok_or(R::Source)?).ok_or(R::Source)?, None))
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

impl Layer {
    /// Number of estimated inner subtractors before a separate animated
    /// inverse matte. Preserve the boundary for optional cutout previews.
    pub fn estimated_inner_masks(&self) -> Option<usize> {
        let n = self.literal.rebased_inner;
        if n == 0 || n + 1 >= self.masks.len() || self.masks[0].mode != "add" || !self.masks[1..].iter().all(|m| m.mode == "subtract" && !m.inverted)
        {
            return None;
        }
        self.masks[1 + n..].iter().any(|m| m.keys.len() > 1 || m.edges.len() > 1).then_some(n)
    }
    /// Compositing mode on a native vector graphic with a typed blend mode.
    pub fn vector_blend(&self) -> Option<&'static str> {
        self.literal.vector_blend
    }
}
type RampView<'a> = (&'a [(f64, [f32; 4])], [f64; 7]);
impl Layer {
    /// Static encoded stops with angle, scale, opacity, blend mode, X/Y offsets and gradient type.
    pub fn style_ramp(&self) -> Option<RampView<'_>> {
        self.literal.style_ramp.as_ref().map(|v| (v.0.as_slice(), v.1))
    }
    /// Layer-local enabled Color Overlay, in display RGB and unit opacity.
    pub fn vector_overlay(&self) -> Option<([f32; 4], &'static str)> {
        self.literal.vector_overlay
    }
    /// Single verified drop shadow on a recovered path.
    pub fn take_vector_shadow(&mut self) -> Option<Shadow> {
        self.literal.vector_shadow.take()
    }
}
fn vector_blend(mode: BlendMode) -> Option<&'static str> {
    match mode {
        BlendMode::Add => Some("add"),
        BlendMode::Screen => Some("screen"),
        BlendMode::Overlay => Some("overlay"),
        BlendMode::Multiply => Some("multiply"),
        BlendMode::Difference => Some("difference"),
        _ => None,
    }
}

// Preserve key positions and holds first. Recover easing after validation,
// so a malformed ease record cannot remove otherwise usable geometry.
fn vector_frames(
    prop: craft_aep::Property<'_, '_>,
    clock: u32,
    count: usize,
    literal: &mut super::literal::Inspection,
) -> Result<Vec<(i32, bool)>, R> {
    use craft_aep::Interpolation;
    if clock == 0 || prop.time_scale() != Some(clock) {
        return Err(R::TimingClock);
    }
    let list = prop.keys().ok_or(R::Animation)?;
    if list.len() != count {
        return Err(R::Animation);
    }
    let mut times = Vec::new();
    for k in list.keyframes() {
        let t = k.time_units().ok_or(R::Animation)?;
        if (t < 0 && !literal.fx_channels.contains("vector_base_geometry")) || times.last().is_some_and(|(last, _)| *last >= t) {
            return Err(R::Animation);
        }
        for mode in [k.interpolation_in(), k.interpolation_out()] {
            match mode {
                Some(Interpolation::Bezier | Interpolation::Linear | Interpolation::Hold) => (),
                _ => return Err(R::Animation),
            }
        }
        times.push((t, k.interpolation_out() == Some(Interpolation::Hold)));
    }
    Ok(times)
}

type ContourKeys = Vec<(i32, Vec<[f64; 6]>)>;

// The runtime interpolates vertices and relative handles linearly. Sample
// the common easing curve at local frame boundaries, subject to the same
// vertex and key caps as the original track. Always retain every source key.
fn ease_contours(
    keys: &mut ContourKeys,
    prop: craft_aep::Property<'_, '_>,
    delay: i32,
    frame: u32,
    preview: bool,
    literal: &mut super::literal::Inspection,
) {
    use craft_aep::Interpolation as I;
    let Some(list) = prop.keys() else { return };
    let frames: Vec<_> = list.keyframes().collect();
    let mut extra = Vec::new();
    for pair in frames.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let left = a.interpolation_out() == Some(I::Bezier);
        let right = b.interpolation_in() == Some(I::Bezier);
        if a.interpolation_out() == Some(I::Hold) || !(left || right) {
            continue;
        }
        let mut sample = |extra: &mut ContourKeys| {
            let t = a.time_units()?.checked_add(delay)?;
            let i = keys.binary_search_by_key(&t, |x| x.0).ok()?;
            let out = if left {
                let k = a.ease()?;
                Some((k.out_speed, k.out_influence))
            } else {
                None
            };
            let incoming = if right {
                let k = b.ease()?;
                Some((k.in_speed, k.in_influence))
            } else {
                None
            };
            if out.into_iter().chain(incoming).any(|(v, _)| v != 0.) {
                literal.fx_channels.insert("vector_temporal_velocity");
            }
            let (curve, estimated) = match super::curves::Ease::contour(out, incoming) {
                Some(c) => (c, false),
                None if preview => (super::curves::Ease::stopped_end(out, incoming)?, true),
                None => return None,
            };
            let budget = 256.min(8192usize.checked_div(keys[i].1.len())?).checked_sub(keys.len() + extra.len())?;
            let before = extra.len();
            sample_contour(&keys[i], keys.get(i + 1)?, frame, curve, budget, extra)?;
            if estimated && extra.len() > before {
                literal.fx_channels.insert("vector_temporal_estimated");
                literal.skipped_animation = true;
            }
            Some(())
        };
        if sample(&mut extra).is_none() {
            literal.fx_channels.insert("vector_temporal_linear");
        }
    }
    if !extra.is_empty() {
        literal.fx_channels.insert("vector_temporal_eased");
        keys.extend(extra);
        keys.sort_unstable_by_key(|k| k.0);
    }
}

type ContourKey = (i32, Vec<[f64; 6]>);
pub(super) fn sample_contour(
    a: &ContourKey,
    b: &ContourKey,
    frame: u32,
    curve: super::curves::Ease,
    budget: usize,
    extra: &mut ContourKeys,
) -> Option<()> {
    let (start, end, step) = (i64::from(a.0), i64::from(b.0), i64::from(frame));
    if step == 0 || end <= start || a.1.len() != b.1.len() {
        return None;
    }
    let first = (start.div_euclid(step) + 1) * step;
    if first >= end {
        return Some(());
    }
    if (end - 1 - first) / step + 1 > i64::try_from(budget).ok()? {
        return None;
    }
    for t in (first..end).step_by(frame as usize) {
        let u = curve.at((t - start) as f64 / (end - start) as f64);
        let points = a.1.iter().zip(&b.1).map(|(x, y)| super::masks::mix(x, y, u)).collect();
        extra.push((t as i32, points));
    }
    Some(())
}
fn vector_keys(paths: &[craft_aep::ShapePath], times: Vec<(i32, bool)>, delay: i32, offset: [f64; 2]) -> Result<(ContourKeys, [f64; 2]), R> {
    bounded_contours(paths, times, delay, offset, false)
}

// Partial path previews rasterize the contour itself. Long diagonals can
// travel far from the layer origin while covering a small area per frame.
fn outline_carrier(extent: [f64; 2]) -> [f64; 2] {
    let [x, y] = extent.map(|v| v.max(0.5));
    let fit = (8192. / x.max(y)).min(2047. / (x * y).sqrt()).min(1.);
    [x, y].map(|v| (v * fit).max(0.5))
}

#[test]
fn large_outline_keeps_authored_coordinates_inside_bounded_carrier() -> Result<(), R> {
    let shape = craft_aep::ShapePath {
        bbox: [0., 0., 6000., 5000.],
        closed_flag: 1,
        open: false,
        points: [[0., 0.], [1., 0.], [1., 1.], [0., 1.]].into_iter().flat_map(|v| [v; 3]).collect(),
    };
    let (keys, extent) = bounded_contours(&[shape], vec![(0, false)], 0, [0., 0.], true)?;
    assert!(extent[0] * extent[1] * 4. <= 16_777_216.);
    assert_eq!(&keys[0].1[2][..2], &[6000., 5000.]);
    assert_eq!(outline_carrier([0., 20.]), [0.5, 20.]);
    Ok(())
}

fn bounded_contours(
    paths: &[craft_aep::ShapePath],
    times: Vec<(i32, bool)>,
    delay: i32,
    offset: [f64; 2],
    preview: bool,
) -> Result<(ContourKeys, [f64; 2]), R> {
    checked_contours(paths, times, delay, offset, preview).map(|(keys, extent, _)| (keys, extent))
}

fn checked_contours(
    paths: &[craft_aep::ShapePath],
    times: Vec<(i32, bool)>,
    delay: i32,
    offset: [f64; 2],
    preview: bool,
) -> Result<(ContourKeys, [f64; 2], bool), R> {
    if times.len() != paths.len() {
        return Err(R::Mask);
    }
    let mut keys: Vec<(i32, Vec<[f64; 6]>)> = vec![];
    let mut held = false;
    let mut largest = [0f64; 2];
    let mut extent = [0f64; 2];
    for ((time, hold), s) in times.into_iter().zip(paths) {
        let time = time.checked_add(delay).ok_or(R::TimingClock)?;
        if let Some((last, prev)) = keys.last() {
            if prev.len() != s.vertex_count() {
                return Err(R::ContourTopology);
            }
            if held && time.saturating_sub(*last) > 1 {
                keys.push((time - 1, prev.clone()));
            }
        }
        if (keys.len() + 1) * s.vertex_count() > 8192 {
            return Err(R::ContourKeyBudget);
        }
        let mut points = super::masks::vertices(s, (1., 1.)).ok_or(if preview { R::ContourVertices } else { R::Mask })?;
        let mut min = [f64::INFINITY; 2];
        let mut max = [f64::NEG_INFINITY; 2];
        for point in &mut points {
            for i in 0..2 {
                point[i] += offset[i];
                for n in [point[i], point[i] + point[i + 2], point[i] + point[i + 4]] {
                    min[i] = min[i].min(n);
                    max[i] = max[i].max(n);
                    if n.abs() > (if preview { 32768. } else { 8192. }) || !n.is_finite() {
                        return Err(R::Transform);
                    }
                    extent[i] = extent[i].max(n.abs());
                }
            }
        }
        for i in 0..2 {
            largest[i] = largest[i].max(max[i] - min[i]);
        }
        keys.push((time, points));
        held = hold;
    }
    let mut oversized = false;
    if preview {
        // For a vector outline the stored rectangle is only an editor
        // carrier. The actual bounds come from the path at the sampled
        // time and are clipped at raster_window. Never scale the vertices
        // to fit this metadata rectangle or reject an offscreen endpoint.
        if extent[0] * extent[1] * 4. > 16_777_216. || extent.iter().any(|v| *v > 8192.) {
            extent = largest.map(|v| v * 0.5);
        }
        let bounded = outline_carrier(extent);
        oversized = bounded != extent;
        extent = bounded;
    }
    if extent.iter().any(|n| *n <= 0. || *n > 8192.) || extent[0] * extent[1] * 4. > 16_777_216. {
        return Err(if preview { R::ContourExtent } else { R::Mask });
    }
    Ok((keys, extent, oversized))
}

// Keep the same filtered file order as craft_aep::Layer::shape_groups.
// Never look up a sibling path, paint or expression by its display name.
pub(super) fn group_at<'f, 'a>(layer: craft_aep::Layer<'f, 'a>, index: usize) -> Option<craft_aep::PropGroup<'f, 'a>> {
    let PropNode::Group(root) = layer.properties()?.get("ADBE Root Vectors Group")? else {
        return None;
    };
    root.entries()
        .into_iter()
        .filter_map(|e| match e.node {
            PropNode::Group(group) if e.match_name == "ADBE Vector Group" => Some(group),
            _ => None,
        })
        .nth(index)
}

#[derive(Default)]
pub(super) struct PreviewGroups<'f, 'a> {
    pub shapes: Vec<craft_aep::ShapeGroup>,
    owners: Vec<craft_aep::PropGroup<'f, 'a>>,
    transforms: Vec<Vec<vector_path::Step>>,
    pub tags: std::collections::BTreeSet<&'static str>,
}

impl<'f, 'a> PreviewGroups<'f, 'a> {
    fn visit(&mut self, owner: craft_aep::PropGroup<'f, 'a>, offset: [f64; 2], depth: usize, left: &mut usize) {
        self.visit_with(owner, offset, depth, left, &[]);
    }
    fn visit_with(&mut self, owner: craft_aep::PropGroup<'f, 'a>, offset: [f64; 2], depth: usize, left: &mut usize, ancestors: &[vector_path::Step]) {
        if depth > 4 || *left == 0 {
            self.tags.insert("vector_subgroup_budget");
            return;
        }
        *left -= 1;
        let Some(mut shape) = craft_aep::ShapeGroup::from_group(owner) else {
            return;
        };
        let Some(PropNode::Group(contents)) = owner.get("ADBE Vectors Group") else {
            return;
        };
        let rect_only = shape.items.iter().any(|v| matches!(v, ShapeItem::Rect { .. }))
            && !shape.items.iter().any(|v| matches!(v, ShapeItem::Path { .. } | ShapeItem::Other { .. } | ShapeItem::GradientFill { .. }));
        if rect_only {
            vector_rect::hints(contents, &mut self.tags);
        }
        if !(matches!(shape.position.source, ValueSource::Default | ValueSource::Stored)
            || rect_only && shape.position.source == ValueSource::Keyframed)
        {
            self.tags.insert("vector_group_motion");
            return;
        }
        let path_group = !shape.items.iter().any(|v| matches!(v, ShapeItem::Rect { .. } | ShapeItem::GradientFill { .. }));
        if !ancestors.is_empty() && !path_group {
            self.tags.insert("vector_group_transform");
            return;
        }
        let single_path = path_group
            && shape.items.iter().filter(|v| matches!(v, ShapeItem::Path { .. })).count() == 1
            && !shape.items.iter().any(|v| matches!(v, ShapeItem::Other { .. }));
        let mut step = vector_path::Step::identity(std::array::from_fn(|i| offset[i] + shape.position.value[i]));
        if let Some(PropNode::Group(tr)) = owner.get("ADBE Vector Transform Group") {
            for e in tr.entries() {
                let PropNode::Property(prop) = e.node else {
                    continue;
                };
                let name = e.match_name.as_str();
                if prop.is_animated() || prop.expression_enabled() == Some(true) {
                    if rect_only && matches!(name, "ADBE Vector Position" | "ADBE Vector Group Opacity") {
                        self.tags.insert("vector_rect_dynamic");
                        continue;
                    }
                    self.tags.insert("vector_group_dynamic");
                    return;
                }
                let v = prop.static_value().unwrap_or_default();
                let valid = match name {
                    "ADBE Vector Anchor" if v.len() >= 2 => {
                        shape.position.value[0] -= v[0];
                        shape.position.value[1] -= v[1];
                        true
                    }
                    "ADBE Vector Scale" if path_group && v.len() == 2 && v.iter().all(|x| x.abs() <= 10000. && *x != 0.) => {
                        step.scale = [v[0], v[1]];
                        true
                    }
                    "ADBE Vector Rotation" if path_group && v.len() == 1 && v[0].abs() <= 36000. => {
                        step.degrees = v[0];
                        true
                    }
                    "ADBE Vector Group Opacity" if single_path && v.len() == 1 && (0.0..=100.).contains(&v[0]) => {
                        step.opacity = v[0] / 100.;
                        true
                    }
                    "ADBE Vector Scale" => {
                        v.get(..2) == Some(&[100., 100.]) || rect_only && v.get(..2).is_some_and(|s| s.iter().all(|x| x.abs() <= 10000.))
                    }
                    "ADBE Vector Rotation" => v.first().is_some_and(|a| *a == 0. || rect_only && a.abs() <= 36000.),
                    "ADBE Vector Skew" => v.first() == Some(&0.),
                    "ADBE Vector Group Opacity" => v.first() == Some(&100.) || rect_only && vector_gradient::paint_percent(&v).is_some(),
                    "ADBE Vector Position" | "ADBE Vector Skew Axis" => true,
                    _ => false,
                };
                if !valid {
                    self.tags.insert("vector_group_transform");
                    return;
                }
            }
        }
        for (x, shift) in shape.position.value.iter_mut().zip(offset) {
            *x += shift;
        }
        let offset = shape.position.value;
        let mut chain = ancestors.to_vec();
        if step.active() {
            chain.push(step);
        }
        if shape.items.iter().any(|i| matches!(i, ShapeItem::Path { .. } | ShapeItem::Rect { .. })) {
            if depth != 0 {
                self.tags.insert("vector_subgroup_path");
            }
            self.shapes.push(shape);
            self.owners.push(owner);
            self.transforms.push(chain.clone());
        }
        for e in contents.entries() {
            if e.match_name != "ADBE Vector Group" {
                continue;
            }
            self.tags.insert("vector_subgroup");
            if let PropNode::Group(child) = e.node {
                self.visit_with(child, offset, depth + 1, left, &chain);
            }
            if *left == 0 {
                break;
            }
        }
    }
}

pub(super) fn preview_groups<'f, 'a>(layer: craft_aep::Layer<'f, 'a>) -> PreviewGroups<'f, 'a> {
    let mut groups = PreviewGroups::default();
    let mut left = 16;
    for i in 0..16 {
        let Some(owner) = group_at(layer, i) else {
            break;
        };
        groups.visit(owner, [0.; 2], 0, &mut left);
        if left == 0 {
            break;
        }
    }
    groups
}

#[test]
fn nested_contours_keep_their_own_paint_and_bound_recursion() -> Result<(), R> {
    use craft_aep::{Chunk, PropGroup};
    fn name(s: &str) -> Chunk<'static> {
        let mut raw = s.as_bytes().to_vec();
        raw.resize(40, 0);
        Chunk::data(*b"tdmn", raw)
    }
    fn wrap(entries: Vec<(&str, Chunk<'static>)>) -> Chunk<'static> {
        let mut contents = Vec::new();
        for (key, entry) in entries {
            contents.extend([name(key), entry]);
        }
        contents.push(name("ADBE Group End"));
        Chunk::list(*b"tdgp", vec![name("ADBE Vectors Group"), Chunk::list(*b"tdgp", contents), name("ADBE Group End")])
    }
    let leaf = |paint| wrap(vec![("ADBE Vector Shape - Group", Chunk::list(*b"tdgp", vec![])), (paint, Chunk::list(*b"tdgp", vec![]))]);
    let nested = wrap(vec![("ADBE Vector Group", leaf("ADBE Vector Graphic - Stroke")), ("ADBE Vector Group", leaf("ADBE Vector Graphic - Fill"))]);
    let owner = PropGroup::from_chunk(&nested).ok_or(R::Graph)?;
    let mut groups = PreviewGroups::default();
    groups.visit(owner, [3., 8.], 0, &mut 16);
    assert_eq!(groups.shapes.len(), 2);
    assert_eq!(groups.shapes[0].position.value, [3., 8.]);
    assert!(matches!(groups.shapes[0].items.get(1), Some(ShapeItem::Stroke { .. })));
    assert!(matches!(groups.shapes[1].items.get(1), Some(ShapeItem::Fill { .. })));
    let mut limited = PreviewGroups::default();
    limited.visit(owner, [0.; 2], 4, &mut 16);
    assert!(limited.shapes.is_empty());
    assert!(limited.tags.contains("vector_subgroup_budget"));
    Ok(())
}

// Resolve a direct, static color expression through its exact composition,
// layer and effect slot. Never infer a source from a coincident RGB value.
type VectorPaint = ([f32; 4], (u32, u32, usize, usize));
fn vector_color<'f, 'a>(p: &Project<'f, 'a>, layer: craft_aep::Layer<'f, 'a>, expr: &str) -> Option<VectorPaint> {
    let (owner, field, slot) = super::controllers::linked_color(p, layer, expr).ok()?;
    let id = p.all_items().into_iter().find_map(|item| {
        item.comp()?
            .layers()
            .take(128)
            .any(|l| l.chunk().as_chunk().zip(owner.chunk().as_chunk()).is_some_and(|(a, b)| std::ptr::eq(a, b)))
            .then(|| item.id())
            .flatten()
    })?;
    Some((color::static_color(&field)?, (id, owner.header()?.id, slot, field.index)))
}

pub(super) fn vector_stroke<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: craft_aep::Layer<'f, 'a>,
    h: &CompHeader,
    group: craft_aep::PropGroup<'f, 'a>,
    stroke: &craft_aep::Stroke,
    literal: &mut super::literal::Inspection,
) -> Option<([f32; 4], f64)> {
    let PropNode::Group(props) = group.find(&["ADBE Vectors Group", "ADBE Vector Graphic - Stroke"])? else {
        return None;
    };
    let width_prop = match props.get("ADBE Vector Stroke Width") {
        Some(PropNode::Property(w)) if !w.is_animated() => Some(w),
        None if stroke.width.is_none() => None,
        _ => return None,
    };
    let mut color = match props.get("ADBE Vector Stroke Color") {
        None if stroke.color.is_none() => {
            // T4 verified the default white in the same Stroke group.
            // A present but unreadable property must never take this path.
            literal.fx_channels.insert("vector_stroke_default");
            [1.; 4]
        }
        Some(PropNode::Property(c)) if !c.is_animated() && c.expression_enabled() == Some(true) => {
            let (paint, key) = vector_color(p, layer, &c.expression()?)?;
            literal.stroke_source = Some(key);
            literal.fx_channels.insert("vector_stroke_link");
            paint
        }
        Some(PropNode::Property(c)) if !c.is_animated() => {
            let c = stroke.color.as_ref()?;
            if c.source != ValueSource::Stored {
                return None;
            }
            rgba(c.value)?
        }
        _ => return None,
    };
    let width = if width_prop.is_none() {
        literal.fx_channels.insert("vector_stroke_width_default");
        2.
    } else if let Some(w) = width_prop.filter(|v| v.expression_enabled() == Some(true)) {
        super::controllers::linked_scalar(p, layer, h, &w.expression()?)?
    } else {
        let w = stroke.width.as_ref()?;
        if w.source != ValueSource::Stored {
            return None;
        }
        w.value
    };
    if let Some(op) = props.get("ADBE Vector Stroke Opacity") {
        let PropNode::Property(op) = op else { return None };
        let alpha = if !op.is_animated() && op.expression_enabled() != Some(true) {
            vector_gradient::paint_percent(&op.static_value()?)?
        } else {
            let keys = super::controllers::group_opacity(p, layer, h, op, 0, &mut vec![])?;
            let alpha = keys.first()?.1;
            if !(0.0..=1.).contains(&alpha) || keys.iter().any(|k| k.1 != alpha) {
                return None;
            }
            alpha
        };
        color[3] *= alpha as f32;
    }
    ((0.001..=1000.).contains(&width) && color[3] > 0.).then_some((color, width))
}

// A single closed contour is rendered as a bounded rectangle with a
// matching layer-local mask. Shape paths use pixels, unlike solid masks.
fn vector_plate<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: craft_aep::Layer<'f, 'a>,
    masks: &mut Vec<super::masks::Mask>,
    selected: Option<(usize, usize)>,
    h: &CompHeader,
    delay: i32,
    literal: &mut super::literal::Inspection,
) -> Result<Content, R> {
    let (groups, group, index, transforms) = if let Some((i, _)) = selected {
        if !literal.fx_channels.contains("vector_base_geometry") {
            return Err(R::LayerLimit);
        }
        let selected = preview_groups(layer);
        let owner = *selected.owners.get(i).ok_or(R::Graph)?;
        literal.fx_channels.insert("vector_group_geometry");
        (selected.shapes, owner, i, selected.transforms.get(i).ok_or(R::Graph)?.clone())
    } else {
        let groups = layer.shape_groups();
        if groups.len() != 1 {
            return Err(R::LayerLimit);
        }
        (groups, group_at(layer, 0).ok_or(R::Graph)?, 0, vec![])
    };
    let g = groups.get(index).ok_or(R::LayerLimit)?;
    if masks.len() >= 16
        || !(matches!(g.position.source, ValueSource::Default | ValueSource::Stored)
            || selected.is_some() && g.position.source == ValueSource::Keyframed)
    {
        return Err(R::Transform);
    }
    let mut rect = None;
    let mut shapes = None;
    let selected_path = selected.map_or(0, |s| s.1);
    let mut path_index = 0;
    let mut rect_index = 0;
    let mut contour_index = 0;
    let mut selected_contour = 0;
    let preview = literal.fx_channels.contains("vector_base_geometry");
    let mut stroke_style = None;
    let mut fill = None;
    let mut gradient = None;
    for (index, item) in g.items.iter().enumerate() {
        match item {
            ShapeItem::Rect { size, .. } if preview => {
                if path_index == selected_path {
                    let size = match size {
                        Some(v) if matches!(v.source, ValueSource::Stored | ValueSource::Keyframed) => v.value,
                        None => {
                            // AEP examples 333/519: a 100 px square omits
                            // the size record. Resolve by item occurrence.
                            let Some(PropNode::Group(items)) = group.get("ADBE Vectors Group") else { return Err(R::Shape) };
                            let Some(PropNode::Group(props)) =
                                items.entries().into_iter().filter(|e| e.match_name == "ADBE Vector Shape - Rect").nth(rect_index).map(|e| e.node)
                            else {
                                return Err(R::Shape);
                            };
                            if props.get("ADBE Vector Rect Size").is_some() {
                                return Err(R::Shape);
                            }
                            literal.fx_channels.insert("vector_rect_default_size");
                            [100.; 2]
                        }
                        _ => return Err(R::Shape),
                    };
                    let pos = g
                        .details
                        .iter()
                        .find_map(|d| match d {
                            craft_aep::ShapeDetail::RectPosition { item_index, position }
                                if *item_index == index
                                    && matches!(position.source, ValueSource::Stored | ValueSource::Default | ValueSource::Keyframed) =>
                            {
                                Some(position.value)
                            }
                            _ => None,
                        })
                        .ok_or(R::Shape)?;
                    rect = Some((size, pos, rect_index));
                }
                rect_index += 1;
                path_index += 1;
            }
            ShapeItem::Path { paths, .. } if selected.is_some() || shapes.is_none() => {
                contour_index += 1;
                if path_index == selected_path {
                    selected_contour = contour_index - 1;
                    shapes = Some(paths);
                }
                path_index += 1;
            }
            ShapeItem::Other { match_name, .. }
                if preview
                    && matches!(
                        match_name.as_str(),
                        "ADBE Vector Filter - Trim" | "ADBE Vector Filter - Repeater" | "ADBE Vector Filter - Merge" | "ADBE Vector Filter - Offset"
                    ) =>
            {
                literal.fx_channels.insert("vector_filter_preview");
            }
            ShapeItem::Other { match_name, .. } if preview && match_name == "ADBE Vector Group" => (),
            ShapeItem::RoundCorners { .. } if preview => {
                literal.fx_channels.insert("vector_filter_preview");
            }
            ShapeItem::Fill { color: Some(c), .. } if c.source == ValueSource::Stored && fill.is_none() => {
                fill = rgba(c.value);
                if let Some(PropNode::Property(prop)) = group.find(&["ADBE Vectors Group", "ADBE Vector Graphic - Fill", "ADBE Vector Fill Color"])
                    && prop.expression_enabled() == Some(true)
                    && !prop.is_animated()
                {
                    if let Some((paint, key)) = prop.expression().and_then(|s| vector_color(p, layer, &s)) {
                        fill = Some(paint);
                        literal.fill_source = Some(key);
                        literal.fx_channels.insert("vector_fill_link");
                    } else {
                        literal.fx_channels.insert("vector_fill_unresolved");
                    }
                }
            }
            ShapeItem::Stroke { stroke, .. } if stroke_style.is_none() => {
                stroke_style = vector_stroke(p, layer, h, group, stroke, literal);
                if stroke_style.is_none() {
                    literal.fx_channels.insert("vector_stroke_omitted");
                }
            }
            ShapeItem::GradientFill { .. } if gradient.is_none() => gradient = Some(index),
            _ => return Err(R::Shape),
        }
    }
    if let Some(index) = gradient {
        if fill.is_none()
            && let Ok(grad) = vector_gradient::read(p, layer, h, g, group, index, &mut literal.fx_channels)
        {
            literal.vector_gradient = Some(grad);
        } else {
            literal.fx_channels.insert("vector_gradient_omitted");
        }
    }
    if fill.is_none() && stroke_style.is_none() && literal.vector_gradient.is_none() {
        return Err(R::Source);
    }
    let mut fill = fill.unwrap_or([0.; 4]);
    if stroke_style.is_some() {
        literal.fx_channels.insert("vector_native_stroke");
    }
    let (mut stroke, mut width) = stroke_style.unwrap_or(([0.; 4], 0.));
    if let Some((size, pos, ordinal)) = rect {
        let (mask, size) =
            vector_rect::project((p, layer, h, delay), group, ordinal, [size, pos, g.position.value], (width, fill[3] == 0.), literal)?;
        masks.insert(0, mask);
        literal.fx_channels.extend(["vector_plate", "vector_rect_preview"]);
        return Ok(Content::Rectangle { size, fill, stroke, width });
    }
    let paths = shapes.ok_or(R::Shape)?;
    if !(1..=256).contains(&paths.len()) {
        return Err(R::Mask);
    }
    let Some(PropNode::Group(contents)) = group.get("ADBE Vectors Group") else {
        return Err(R::Graph);
    };
    let Some(PropNode::Group(path_group)) =
        contents.entries().into_iter().filter(|e| e.match_name == "ADBE Vector Shape - Group").nth(selected_contour).map(|e| e.node)
    else {
        return Err(R::Graph);
    };
    let Some(PropNode::Other(oms)) = path_group.get("ADBE Vector Shape") else {
        return Err(R::Graph);
    };
    if path_index > 1 {
        literal.fx_channels.insert("vector_contour_preview");
    }
    let prop = oms.child_list(b"tdbs").and_then(craft_aep::Property::from_chunk).ok_or(R::Graph)?;
    let mut linked = None;
    if prop.expression_enabled() == Some(true) {
        if literal.vector_gradient.is_none() && !literal.fx_channels.contains("vector_base_geometry") {
            return Err(R::Expression);
        }
        vector_gradient::path_hints(prop, &mut literal.fx_channels);
        match vector_gradient::linked_keys(p, layer, h, prop, g.position.value, preview, literal) {
            Ok(keys) => {
                linked = Some(keys);
                literal.fx_channels.insert("gradient_linked_path");
            }
            Err(tag) => {
                // Partial mode only. Keep the stored contour as a labelled
                // approximation, subject to the same safety checks below.
                if literal.vector_gradient.is_none() {
                    return Err(R::Expression);
                }
                literal.fx_channels.insert(tag);
                literal.fx_channels.insert("gradient_stored_path");
                literal.skipped_animation = true;
            }
        }
    }
    let (mut keys, extent) = if let Some(keys) = linked {
        keys
    } else {
        let times = if prop.is_animated() { vector_frames(prop, h.time_base.timescale, paths.len(), literal)? } else { vec![(0, false)] };
        let open;
        let paths = if preview && paths.iter().any(|s| s.open) {
            let butt = |item: &ShapeItem| {
                let ShapeItem::Stroke { stroke, .. } = item else { return false };
                stroke.cap.value == craft_aep::StrokeCap::Butt && matches!(stroke.cap.source, ValueSource::Stored | ValueSource::Default)
            };
            if width == 0. && !g.items.iter().any(|i| matches!(i, ShapeItem::Stroke { .. })) {
                if paths.iter().map(|s| s.vertex_count()).sum::<usize>() > 8192 {
                    return Err(R::Mask);
                }
                open = paths.iter().map(vector_path::close_fill).collect::<Result<Vec<_>, _>>()?;
                literal.fx_channels.insert("vector_open_fill");
            } else if let [shape] = paths.as_slice()
                && fill[3] == 0.
                && literal.vector_gradient.is_none()
                && literal.stroke_source.is_none()
                && literal.fill_source.is_none()
                && g.items.iter().any(butt)
            {
                open = vec![vector_path::butt_line(shape, width).map_err(|_| R::ContourStrokeLine)?];
                fill = stroke;
                stroke = [0.; 4];
                width = 0.;
                literal.fx_channels.remove("vector_native_stroke");
                literal.fx_channels.insert("vector_open_butt_outline");
            } else {
                return Err(R::ContourOpenStroke);
            }
            &open
        } else {
            paths
        };
        let (mut contours, extent, oversized) = checked_contours(paths, times, delay, g.position.value, preview)?;
        if oversized {
            literal.fx_channels.insert("vector_extended_outline");
        }
        if preview && contours.iter().flat_map(|(_, path)| path).any(|v| v[0].abs() > extent[0] || v[1].abs() > extent[1]) {
            literal.fx_channels.insert("vector_tight_carrier");
        }
        if prop.is_animated() {
            ease_contours(&mut contours, prop, delay, h.time_base.frame_duration, preview, literal);
        }
        (contours, extent)
    };
    let (extent, width, opacity) = if transforms.is_empty() {
        (extent, width, 1.)
    } else {
        let projected = vector_path::project(&mut keys, &transforms, width).map_err(|r| if r == R::Mask { R::ContourTransform } else { r })?;
        literal.fx_channels.insert("vector_path_transform");
        projected
    };
    literal.fx_channels.insert("vector_plate");
    if keys.len() > 1 {
        literal.fx_channels.insert("vector_plate_motion");
    }
    if !masks.is_empty() {
        literal.fx_channels.insert("vector_layer_masks");
    }
    masks.insert(0, super::masks::Mask { mode: "add", inverted: false, opacity, feather: 0., expansion: 0., keys, edges: vec![] });
    Ok(Content::Rectangle { size: extent.map(|x| x * 2.), fill, stroke, width })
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
    let leader = usize::from(!pos.is_empty());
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
    let (Some((x, i)), Some((y, j))) = (axis("ADBE Position_0"), axis("ADBE Position_1")) else { return leader };
    merge_followers(pos, &x, &y, i + j)
}

fn merge_followers(pos: &mut super::formula::Motion, x: &[(i32, f64)], y: &[(i32, f64)], keyed: usize) -> usize {
    let leader = usize::from(!pos.is_empty());
    if keyed == 0 {
        return leader;
    }
    let Some(track) = join_positions(x, y) else { return leader };
    // A spatial leader can remain present alongside separated curves.
    // Prefer their independent timing in a partial projection only if
    // they describe the same endpoints, never a conflicting placement.
    let agrees = |a: &[f64; 2], b: &[f64; 2]| (a[0] - b[0]).abs() < 1e-4 && (a[1] - b[1]).abs() < 1e-4;
    if let (Some(first), Some(last)) = (pos.first(), pos.last())
        && (!agrees(&first.1, &track[0].1) || !agrees(&last.1, &track[track.len() - 1].1))
    {
        return leader;
    }
    *pos = track;
    keyed + leader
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
    if info.blend_mode != BlendMode::Normal && !(partial && info.layer_type == LayerType::Shape && vector_blend(info.blend_mode).is_some()) {
        return Err(R::LayerBlend);
    }
    if !partial && info.parent_id.is_some() {
        return Err(R::ParentLink);
    }

    super::graph::timing::Window::new(&info, duration, clock, partial)
}

pub(super) fn controls_only(layer: craft_aep::Layer<'_, '_>) -> bool {
    if !layer.header().is_some_and(|h| h.is_effects_enabled()) {
        return true;
    }
    let effects = layer.effects();
    effects.len() <= 128
        && effects.iter().all(|e| {
            e.enabled() == Some(false)
                || matches!(
                    e.match_name(),
                    "ADBE Color Control"
                        | "ADBE Slider Control"
                        | "ADBE Checkbox Control"
                        | "ADBE Point Control"
                        | "ADBE Angle Control"
                        | "ADBE Layer Control"
                )
        })
}

pub(super) fn preview_shape(layer: craft_aep::Layer<'_, '_>) -> bool {
    let fx = layer.effects();
    // Only preview authored path paint. vector_plate still validates the
    // actual closed contour, paint and raster bounds before drawing.
    // The opt-out base artwork preview never evaluates an unknown effect.
    let mut tags = Vec::new();
    super::matte::shape_features(layer, &mut tags);
    let authored = (tags.contains(&"path") || tags.contains(&"animated_path")) && tags.iter().any(|t| matches!(*t, "gradient" | "stroke" | "fill"));
    fx.len() <= 128
        && fx.iter().all(|e| {
            e.enabled() == Some(false)
                || (e.enabled() == Some(true)
                    && (authored
                        || matches!(
                            e.match_name(),
                            "ADBE Geometry2"
                                | "ADBE Fill"
                                | "ADBE Transform"
                                | "ADBE Drop Shadow"
                                | "ADBE Color Control"
                                | "ADBE Slider Control"
                                | "ADBE Checkbox Control"
                                | "ADBE Point Control"
                                | "ADBE Angle Control"
                                | "ADBE Layer Control"
                        )))
        })
}

// AE stores solid anchors relative to the top-left in source fractions.
// The native grid is positioned at its center before ancestor transforms.
fn grid_anchor(raw: &[f64], size: [f64; 2]) -> Option<[f64; 2]> {
    let xy = [*raw.first()?, *raw.get(1)?];
    let centered = std::array::from_fn(|i| (xy[i] - 0.5) * size[i]);
    centered.iter().all(|x| x.abs() <= 100_000.).then_some(centered)
}

#[test]
fn grid_anchor_uses_source_size_and_retains_offsets() {
    let size = [800., 200.];
    assert_eq!(grid_anchor(&[0.5, 0.5], size), Some([0., 0.]));
    assert_eq!(grid_anchor(&[0.25, 1.25], size), Some([-200., 150.]));
    assert_eq!(grid_anchor(&[f64::NAN, 0.], size), None);
    assert_eq!(grid_anchor(&[0.], size), None);
}

// Recover an explicit transform on a shape receiver through the same
// bounded sibling lookups as its matte. Never override keyed channels or
// replace independently timed position axes with an estimated pair.
fn receiver_transform<'f, 'a>(
    project: &Project<'f, 'a>,
    layer: craft_aep::Layer<'f, 'a>,
    h: &CompHeader,
    tr: &craft_aep::Transform,
    literal: &mut super::literal::Inspection,
) {
    let Some(props) = layer.properties() else {
        return;
    };
    let split = ["ADBE Position_0", "ADBE Position_1"].iter().any(|name| props.find(&["ADBE Transform Group", name]).is_some());
    for (scale, name, channel) in [(false, "ADBE Position", tr.position), (true, "ADBE Scale", tr.scale_percent)] {
        if (if scale { !literal.scale.is_empty() } else { split || !literal.position.is_empty() })
            || !matches!(channel.source, ValueSource::Default | ValueSource::Stored)
        {
            continue;
        }
        let Some(PropNode::Property(prop)) = props.find(&["ADBE Transform Group", name]) else {
            continue;
        };
        if prop.is_animated() || prop.expression_enabled() != Some(true) || !matches!(prop.dims(), Some(2 | 3)) {
            continue;
        }
        let base = [channel.value[0], channel.value[1]];
        match super::controllers::vector_expr::rectangle_formula(project, layer, h, prop, base, &[]) {
            Ok(keys) if valid_receiver_track(&keys, scale) => {
                if scale {
                    literal.scale = keys;
                    literal.projected |= 16;
                    literal.fx_channels.insert("rect_receiver_scale");
                } else {
                    literal.position = keys;
                    literal.projected |= 8;
                    literal.fx_channels.insert("rect_receiver_position");
                }
            }
            result => {
                literal.fx_channels.insert(if scale { "rect_receiver_scale_blocked" } else { "rect_receiver_position_blocked" });
                literal.fx_channels.insert(result.err().unwrap_or("rect_receiver_range"));
            }
        }
    }
}

fn valid_receiver_track(track: &[(i32, [f64; 2])], scale: bool) -> bool {
    (1..=512).contains(&track.len())
        // A scale crossing zero between keys cannot be inverted when
        // projecting the source matte into receiver-local coordinates.
        && track.windows(2).all(|k| k[0].0 < k[1].0 && (!scale || (0..2).all(|i| k[0].1[i] * k[1].1[i] > 0.)))
        && track.iter().all(|(_, v)| v.iter().all(|n| if scale { (0.01..=1000.).contains(&n.abs()) } else { n.abs() <= 100000. }))
}

#[test]
fn rectangle_receiver_preserves_finite_nonzero_transforms() {
    assert!(valid_receiver_track(&[(0, [0., 0.]), (10, [100., 50.])], false));
    assert!(valid_receiver_track(&[(0, [-60., 50.])], true));
    assert!(!valid_receiver_track(&[(0, [0., 50.])], true));
    assert!(!valid_receiver_track(&[(0, [-25., 50.]), (5, [25., 50.])], true));
    assert!(!valid_receiver_track(&[(0, [f64::NAN, 1.])], false));
    assert!(!valid_receiver_track(&[(0, [1.; 2]), (0, [2.; 2])], false));
}

pub(super) fn convert(
    project: &Project<'_, '_>,
    layer: craft_aep::Layer<'_, '_>,
    comp: &CompHeader,
    duration: Rational,
    partial: bool,
    dependent: bool,
    shape_group: Option<(usize, usize)>,
) -> Result<Layer, R> {
    let window = check(layer, duration, comp.time_base.timescale, partial)?;
    let (mut masks, mask_curves) = super::masks::read(layer, comp, window.delay)?;
    let h = layer.header().ok_or(R::LayerHeader)?;
    let tr = layer.transform(comp.width.into(), comp.height.into()).ok_or(R::Transform)?;
    let (plate, grid) = if partial && h.layer_type == LayerType::Av {
        let (plate, grid) = solid(project, layer)?;
        (Some(plate), grid)
    } else {
        (None, None)
    };
    let stored_plate_anchor = plate.is_some() && tr.anchor_fraction.source == ValueSource::Stored;
    let [x, y, _] = tr.position.value;
    let scale = tr.scale_percent.value[1];
    let rotation = tr.rotation_degrees.value;
    let opacity = tr.opacity_percent.value;
    let mut anchors = if tr.anchor_fraction.source == ValueSource::Default || stored_plate_anchor {
        vec![]
    } else if grid.is_some() && tr.anchor_fraction.source == ValueSource::Keyframed {
        let Some(Content::Rectangle { size, .. }) = &plate else { return Err(R::TransformAnchor) };
        let Some(PropNode::Property(prop)) = layer.properties().and_then(|g| g.find(&["ADBE Transform Group", "ADBE Anchor Point"])) else {
            return Err(R::TransformAnchor);
        };
        if prop.expression_enabled() == Some(true) || prop.time_scale() != Some(comp.time_base.timescale) {
            return Err(R::TransformAnchor);
        }
        super::curves::keys(prop, |v| grid_anchor(v, *size)).ok_or(R::TransformAnchor)?
    } else if partial && matches!(h.layer_type, LayerType::Text | LayerType::Shape) && tr.anchor_fraction.source != ValueSource::Unreadable {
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
        super::controllers::apply(project, layer, comp, &mut literal, super::controllers::Scope::Layer);
        if h.layer_type == LayerType::Shape && shape_group.is_some() && layer.track_matte().is_some() {
            receiver_transform(project, layer, comp, &tr, &mut literal);
        }
    }
    literal.grid = grid;
    if grid.is_some() {
        // Instance values are approximate when a controller cannot be resolved.
        literal.skipped_effects = false;
        literal.fx_channels.insert("grid_base_preview");
        if !anchors.is_empty() {
            literal.fx_channels.insert("grid_keyed_anchor");
        }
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
        LayerType::Shape if partial && shape_group.is_none() && controls_only(layer) => match rectangle(&layer) {
            Some(c) => c,
            None => vector_plate(project, layer, &mut masks, shape_group, comp, window.delay, &mut literal)?,
        },
        LayerType::Shape if partial && (preview_shape(layer) || controls_only(layer)) => {
            // Only a bounded, closed shape from the author's own paint is
            // available here. Expose it separately from validated effects.
            literal.fx_channels.insert("vector_base_geometry");
            literal.skipped_effects = !controls_only(layer);
            vector_plate(project, layer, &mut masks, shape_group, comp, window.delay, &mut literal)?
        }
        LayerType::Shape if fx.is_empty() => rectangle(&layer).ok_or(R::Shape)?,
        LayerType::Shape => return Err(R::Effect),
        LayerType::Av => plate.ok_or(R::LayerType)?,
        _ => return Err(R::LayerType),
    };
    if partial && h.layer_type == LayerType::Shape {
        literal.vector_blend = vector_blend(h.blend_mode);
        if literal.vector_blend.is_some() {
            literal.fx_channels.insert("vector_composite");
        }
    }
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
    if partial && h.layer_type == LayerType::Text {
        super::character::project(project, layer, comp, window.delay, &mut result.literal);
    }
    if result.literal.fx_channels.contains("vector_base_geometry") {
        super::geometry::apply(project, layer, comp, window.delay, &mut result, duration)?;
        result.literal.vector_shadow = projected_shadow(project, &fx, window.delay, comp.time_base.timescale);
        if result.literal.vector_shadow.is_some() {
            result.literal.fx_channels.insert("vector_native_shadow");
        }
    }
    Ok(result)
}

#[cfg(test)]
mod position_tests {
    #[test]
    fn path_ease_keeps_source_endpoints_and_interpolates_handles() -> Result<(), super::R> {
        use crate::composition::curves::Ease;
        let curve = || Ease::contour(Some((0., 1. / 3.)), Some((0., 1. / 3.))).ok_or(super::R::Animation);
        let a = (-4, vec![[0.; 6]; 2]);
        let b = (12, vec![[32.; 6]; 2]);
        let mut extra = vec![];
        assert!(super::sample_contour(&a, &b, 4, curve()?, 2, &mut extra).is_none());
        assert!(extra.is_empty());
        super::sample_contour(&a, &b, 4, curve()?, 3, &mut extra).ok_or(super::R::Animation)?;
        assert_eq!(extra.iter().map(|p| p.0).collect::<Vec<_>>(), vec![0, 4, 8]);
        for (sample, v) in extra.iter().zip([5., 16., 27.]) {
            assert!(sample.1.iter().flatten().all(|x| (x - v).abs() < 1e-6));
        }
        assert!(Ease::contour(Some((1., 0.5)), None).is_none());
        Ok(())
    }
    #[test]
    fn contour_offsets_keep_handles_and_hold_frames() -> Result<(), super::R> {
        let first = craft_aep::ShapePath {
            bbox: [0., 0., 1., 1.],
            closed_flag: 1,
            open: false,
            points: vec![[0., 0.], [0.5, 0.], [1., 0.5], [1., 1.], [0.5, 1.], [0., 0.25]],
        };
        let mut last = first.clone();
        last.points[0][0] = 0.2;
        let paths = [first, last];
        let times = vec![(0, true), (15, false)];
        let (keys, extent) = super::vector_keys(&paths, times.clone(), -2, [10., 20.])?;
        assert_eq!(extent, [11., 21.]);
        assert_eq!(keys[0].1[0], [10., 20., 0., 0.25, 0.5, 0.]);
        assert_eq!((keys[0].0, keys[1].0, keys[2].0), (-2, 12, 13));
        assert_eq!(keys[0].1, keys[1].1);
        assert_ne!(keys[1].1, keys[2].1);
        assert!(super::vector_keys(&paths, times.clone(), 0, [6000., 6000.]).is_err());
        let (preview, extent) = super::bounded_contours(&paths, times.clone(), 0, [6000., 6000.], true)?;
        assert!(extent.iter().all(|v| *v <= 1.));
        assert_eq!(preview[0].1[0][0], 6000.);
        let mut bad = paths;
        bad[1].open = true;
        assert!(super::vector_keys(&bad, times, 0, [0., 0.]).is_err());
        Ok(())
    }
    #[test]
    fn tier_one_stroke_default_comes_from_absent_color() -> Result<(), super::R> {
        use super::{Content, Project, PropNode, R};
        let Some(dir) = craft_testkit::corpus::pinned(Some("CRAFT_MOGRT"), include_str!("../../tests/it/local.tsv")) else { return Ok(()) };
        let data = std::fs::read(dir.join("04-no-controls.mogrt")).map_err(|_| R::Graph)?;
        let report = crate::read(data.into(), &crate::Options::default()).map_err(|_| R::Graph)?;
        let Some(crate::Project::Aep { bytes, .. }) = &report.template.project else { return Err(R::Graph) };
        let file = craft_aep::parse(bytes).map_err(|_| R::Graph)?;
        let p = Project::new(&file).ok_or(R::Graph)?;
        let (id, comps) = crate::composition::graph::index(&p, &report.template).ok_or(R::Graph)?;
        let layer = comps.get(&id).ok_or(R::Graph)?.layers().find(|l| super::rectangle(l).is_some()).ok_or(R::Shape)?;
        let Some(PropNode::Group(stroke)) = layer
            .properties()
            .and_then(|g| g.find(&["ADBE Root Vectors Group", "ADBE Vector Group", "ADBE Vectors Group", "ADBE Vector Graphic - Stroke"]))
        else {
            return Err(R::Shape);
        };
        // T4's authored 2 px white stroke has an actual stroke group.
        // Missing default color and unreadable data are different states.
        assert!(stroke.get("ADBE Vector Stroke Color").is_none());
        let Some(Content::Rectangle { stroke, width, .. }) = super::rectangle(&layer) else { return Err(R::Shape) };
        assert_eq!((stroke, width), ([1.; 4], 2.));
        Ok(())
    }
    #[test]
    fn only_known_shape_composites_are_mapped() {
        use super::{BlendMode, vector_blend};
        assert_eq!(vector_blend(BlendMode::Screen), Some("screen"));
        assert_eq!(vector_blend(BlendMode::Other(0)), None);
        assert_eq!(vector_blend(BlendMode::Normal), None);
    }

    #[test]
    fn one_keyed_follower_uses_the_other_static_axis() {
        let mut pos = vec![(0, [10., 40.]), (10, [20., 40.])];
        assert_eq!(super::merge_followers(&mut pos, &[(0, 0.)], &[(0, 0.)], 0), 1);
        assert_eq!(super::merge_followers(&mut pos, &[(0, 10.), (10, 20.)], &[(0, 1.)], 1), 1);
        assert_eq!(pos[0].1, [10., 40.]);
        assert_eq!(super::merge_followers(&mut pos, &[(0, 10.), (5, 18.), (10, 20.)], &[(0, 40.)], 1), 2);
        assert_eq!(pos, [(0, [10., 40.]), (5, [18., 40.]), (10, [20., 40.])]);
    }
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
