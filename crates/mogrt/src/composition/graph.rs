//! Resolve a unique root and preserve composition boundaries alongside projected geometry.
//! A property is identified by both its composition and its layer.
use super::{Layer, Reason as R, layers};
use crate::{Project, Template};
use craft_aep::{Comp, CompHeader, LayerType, Rational, ValueSource};
use std::collections::{HashMap, HashSet};

#[path = "parent.rs"]
pub(super) mod parent;
#[path = "sampled.rs"]
mod sampled;
#[path = "spatial.rs"]
mod spatial;
pub use spatial::{NestedBlur, NestedSpace};
#[path = "timing.rs"]
pub(super) mod timing;

pub(super) type Index<'f, 'a> = HashMap<u32, Comp<'f, 'a>>;

impl Layer {
    /// Outer to inner precomposition instances. Each tuple contains the
    /// owning composition ID, AV layer ID, opacity percentage and opacity
    /// keys on the presentation clock. Use the whole prefix as identity,
    /// since several AV layers may reference a single source composition.
    pub fn nested_groups(&self) -> &[super::literal::NestedGroup] {
        &self.literal.groups
    }

    /// Leaf opacity percentage and keys before applying any parent fades.
    /// The ordinary opacity fields still describe the flattened projection.
    pub fn local_opacity(&self) -> (f64, &[(i32, f64)]) {
        match &self.literal.local_opacity {
            Some((base, keys)) => (*base, keys),
            None => (self.opacity, &self.opacities),
        }
    }

    fn retain_group(&mut self, owner: u32, instance: u32, opacity: f64, fades: &[(i32, f64)]) {
        // Capture before the first multiplication. Dividing the flattened
        // result by the parent loses the leaf during a fully transparent fade.
        if self.literal.local_opacity.is_none() {
            self.literal.local_opacity = Some((self.opacity, self.opacities.clone()));
        }
        self.literal.groups.insert(0, (owner, instance, opacity, fades.to_vec()));
    }
}

pub(super) fn index<'f, 'a>(p: &craft_aep::Project<'f, 'a>, source: &Template) -> Option<(u32, Index<'f, 'a>)> {
    let mut comps = HashMap::new();
    for item in p.all_items() {
        if let Some(c) = item.comp()
            && (comps.len() >= 128 || comps.insert(item.id()?, c).is_some())
        {
            return None;
        }
    }
    if comps.len() == 1 {
        return Some((*comps.keys().next()?, comps));
    }
    let Project::Aep { composition_hint, .. } = source.project.as_ref()? else { return None };
    let hint = composition_hint.as_deref().unwrap_or(&source.name);
    let mut roots = comps.iter().filter_map(|(&id, c)| (c.name().as_deref() == Some(hint)).then_some(id));
    let root = roots.next()?;
    if roots.next().is_some() {
        return None;
    }
    Some((root, comps))
}

type Playback = (Rational, Option<(u64, u64)>);

/// Never retime keys. A shorter duration must identify an explicit work
/// area or end on the same last frame as the full composition.
pub(super) fn playback(h: &CompHeader, full: Rational, declared: &crate::Ratio, fps: Option<&crate::Ratio>) -> Result<Playback, R> {
    if declared.numerator == 0 || declared.denominator == 0 || full.num <= 0 || full.den <= 0 {
        return Err(R::Duration);
    }
    let declared_ticks = |v: Rational| i128::from(v.den) * i128::from(declared.numerator);
    let source_ticks = |v: Rational| i128::from(v.num) * i128::from(declared.denominator);
    if source_ticks(full) == declared_ticks(full) {
        return Ok((full, None));
    }
    if h.work_area_start_units != 0 {
        return Err(R::DurationWorkArea);
    }
    let frame = h.time_base.frame_duration;
    let clock = h.time_base.timescale;
    let rate = fps.ok_or(R::DurationClock)?;
    if frame == 0 || clock == 0 || rate.denominator == 0 {
        return Err(R::DurationClock);
    }
    if u128::from(frame) * u128::from(rate.numerator) != u128::from(clock) * u128::from(rate.denominator) {
        if let Some(end) = h.work_area_end_units
            && Rational::new(end.into(), clock.into()) != full.reduced()
        {
            return Err(R::DurationWorkArea);
        }
        return ntsc(h.time_base, full, declared, rate).map(|ratio| (full, Some(ratio)));
    }
    if let Some(end) = h.work_area_end_units {
        let trim = Rational { num: end.into(), den: clock.into() };
        if !end.is_multiple_of(frame) || !covers(full, trim) {
            return Err(R::DurationWorkArea);
        }
        if source_ticks(trim) == declared_ticks(trim) {
            return Ok((trim, None));
        }
        if trim.reduced() != full.reduced() {
            return Err(R::DurationWorkArea);
        }
    }
    // Both count intervals are [0, end). A one-tick extension across a
    // frame boundary creates another visible frame and must fail.
    let frames = |num: u128, den: u128| (num * u128::from(clock)).div_ceil(den * u128::from(frame));
    if frames(declared.numerator.into(), declared.denominator.into()) != frames(full.num as u128, full.den as u128) {
        return Err(R::DurationFrames);
    }
    if declared_ticks(full) > source_ticks(full) {
        return Err(R::Duration);
    }
    Ok((full, None))
}

// Only the enumerated package rates and exact decimal or nominal source
// clocks qualify. Never infer a rate from the duration alone.
fn ntsc(base: craft_aep::TimeBase, full: Rational, declared: &crate::Ratio, fps: &crate::Ratio) -> Result<(u64, u64), R> {
    let ((n, d), _) = craft_aep::TimeBase::NTSC
        .into_iter()
        .find(|&((n, d), _)| u128::from(n) * u128::from(fps.denominator) == u128::from(d) * u128::from(fps.numerator))
        .ok_or(R::DurationClock)?;
    let clock = u128::from(base.timescale);
    let frame = u128::from(base.frame_duration);
    // 30000/1000 = 30, 30000*999/1000000 = 29.97, etc.
    if clock * 1000 != frame * u128::from(n) && clock * 1_000_000 != frame * u128::from(n) * 999 {
        return Err(R::DurationClock);
    }
    let source = full.num as u128 * clock;
    let source_den = full.den as u128 * frame;
    let package = u128::from(declared.numerator) * u128::from(n);
    let package_den = u128::from(declared.denominator) * u128::from(d);
    if !source.is_multiple_of(source_den) || !package.is_multiple_of(package_den) || source / source_den != package / package_den {
        return Err(R::DurationFrames);
    }
    Ok((d.into(), u64::from(base.frame_duration) * u64::from(n)))
}

pub(super) fn covers(span: Rational, duration: Rational) -> bool {
    span.den > 0
        && duration.den > 0
        && duration.num > 0
        && i128::from(span.num) * i128::from(duration.den) >= i128::from(duration.num) * i128::from(span.den)
}

#[derive(Clone, Copy)]
pub(super) struct Scope<'s> {
    pub duration: Rational,
    pub path: Option<&'s [u32]>,
    pub dependent: bool,
    pub shape_group: Option<(usize, usize)>,
}

type Route = (Vec<u32>, Vec<usize>);
/// Enumerate each visible path. A repeated source is usable only if every
/// projected instance is supported, within the depth and fan-out bounds.
pub(super) fn routes(comps: &Index<'_, '_>, root: u32, target: &super::Target) -> Result<Vec<Route>, &'static str> {
    let mut pending = vec![root];
    let mut visited = HashSet::new();
    let mut parents = HashMap::new();
    let mut positions = HashMap::new();
    let mut count = 0;
    while let Some(cid) = pending.pop() {
        if !visited.insert(cid) {
            continue;
        }
        for (order, l) in comps.get(&cid).ok_or("graph")?.layers().enumerate() {
            count += 1;
            if order >= 128 || count > 1024 {
                return Err("layer_limit");
            }
            let info = l.header().ok_or("layer_header")?;
            let visible = info.is_enabled() && !info.is_guide();
            if positions.insert((cid, info.id), (order, visible)).is_some() {
                return Err("layer_limit");
            }
            if visible
                && info.layer_type == LayerType::Av
                && !info.is_null_object()
                && let Some(child) = info.source_id
                && comps.contains_key(&child)
            {
                parents.entry(child).or_insert_with(Vec::new).push((cid, info.id));
                pending.push(child);
            }
        }
    }
    let mut paths = vec![];
    let mut todo = vec![((target.composition, target.layer), Vec::new(), Vec::new())];
    while let Some((node, mut path, mut stack)) = todo.pop() {
        if path.len() > 8 {
            return Err("graph");
        }
        let &(order, visible) = positions.get(&node).ok_or("unreachable_source")?;
        if !visible {
            return Err("hidden_source");
        }
        path.push(node.1);
        stack.push(order);
        if node.0 == root {
            if parents.contains_key(&root) {
                return Err("graph");
            }
            path.reverse();
            stack.reverse();
            paths.push((path, stack));
        } else {
            for &parent in parents.get(&node.0).ok_or("unreachable_source")? {
                if todo.len() + paths.len() >= 16 {
                    return Err("repeated_source");
                }
                todo.push((parent, path.clone(), stack.clone()));
            }
        }
    }
    Ok(paths)
}

// Each partial walk sees only its own leaves. Blur consumes the combined
// image, so if any sibling cannot supply coverage, omit the shared blur
// for this instance only. Never discard spatial tracks to resolve an
// effect mismatch or propagate it to a different use of the same source.
pub(super) fn reconcile_blur(layers: &mut [Layer]) {
    let mut missing = HashSet::new();
    for l in layers.iter() {
        let mut path = vec![];
        for (group, space) in l.nested_groups().iter().zip(l.nested_spaces()) {
            path.push((group.0, group.1));
            if space.blur.is_none() {
                missing.insert(path.clone());
            }
        }
    }
    for l in layers {
        let mut path = vec![];
        let mut removed = false;
        for i in 0..l.nested_groups().len().min(l.literal.spaces.len()) {
            let group = &l.nested_groups()[i];
            path.push((group.0, group.1));
            if missing.contains(&path) && l.literal.spaces[i].blur.take().is_some() {
                removed = true;
            }
        }
        if removed {
            l.literal.fx_channels.insert("av_box_blur_partial_group");
            if l.literal.spaces.iter().all(|s| s.blur.is_none()) {
                for tag in ["av_box_blur_projected", "av_box_blur_animated", "av_box_blur_zero"] {
                    l.literal.fx_channels.remove(tag);
                }
            }
        }
    }
}

#[test]
fn shared_blur_fallback_is_instance_local() {
    let leaf = |id, enabled: bool| {
        let mut l = tests::child();
        l.retain_group(1, id, 100., &[]);
        l.literal.spaces.push(spatial::NestedSpace {
            motion: vec![(0, [1.; 7])],
            masks: vec![],
            projected: vec![],
            blur: enabled.then_some(spatial::NestedBlur { radius: vec![(0, 4.)], iterations: 1, axes: 3, repeat: false, size: [400, 300] }),
        });
        l
    };
    let mut group = [leaf(8, true), leaf(8, false), leaf(9, true)];
    reconcile_blur(&mut group);
    assert_eq!(group.each_ref().map(|l| l.nested_spaces()[0].blur.is_some()), [false, false, true]);
    assert!(group.iter().all(|l| l.nested_spaces()[0].motion.len() == 1));
}

#[derive(Clone, Copy)]
enum MattePass {
    Project,
    RepairInner,
    Stored,
}
impl MattePass {
    fn project(self, group: &[Layer]) -> bool {
        match self {
            Self::Project => true,
            Self::Stored => false,
            // Only the first subtractor group is in the measured leaf's
            // approximate coordinate system. Keep outer masks on their
            // own clocks and reuse the normal geometry and budget checks.
            Self::RepairInner => !matches!(group, [l] if l.masks.len() == 1
                && l.masks[0].mode == "add"
                && l.literal.fx_channels.contains("vector_rect_measured")
                && l.literal.fx_channels.contains("vector_rect_approximate")),
        }
    }
}

pub(super) fn flatten(p: &craft_aep::Project<'_, '_>, comps: &Index<'_, '_>, root: u32, scope: Scope) -> Result<Vec<Layer>, R> {
    let mut seen = HashSet::new();
    // A dense expression can exceed a nested mask's retiming or vertex
    // budget. Retry only that preview path with the stored plate transform.
    match visit(p, comps, root, &mut seen, 0, scope, MattePass::Project) {
        Err(reason @ (R::TimingRemap | R::Mask)) if scope.path.is_some() => {
            // A failed overlap proof on a nested measured shape need not
            // discard the independently evaluated outer matte. Require a
            // recovered inner group and an animated outer stack before
            // accepting this retry. Keep the bounded full retry otherwise.
            if matches!(reason, R::Mask) && scope.path.is_some_and(|p| p.len() > 1) {
                seen.clear();
                if let Ok(mut result) = visit(p, comps, root, &mut seen, 0, scope, MattePass::RepairInner)
                    && let [l] = result.as_mut_slice()
                    && l.estimated_inner_masks().is_some()
                {
                    l.literal.fx_channels.insert("matte_inner_transform_fallback");
                    return Ok(result);
                }
            }
            seen.clear();
            let mut layers = visit(p, comps, root, &mut seen, 0, scope, MattePass::Stored)?;
            for l in &mut layers {
                l.literal.fx_channels.insert("matte_stored_timing_fallback");
                l.literal.fx_channels.insert(if matches!(reason, R::Mask) { "matte_stored_mask_limit" } else { "matte_stored_remap_limit" });
            }
            Ok(layers)
        }
        result => result,
    }
}

#[test]
fn repair_preserves_independent_outer_matte_and_unrelated_siblings() {
    let mut l = tests::child();
    let mask = super::masks::Mask {
        mode: "add",
        inverted: false,
        opacity: 1.,
        feather: 0.,
        expansion: 0.,
        edges: vec![],
        keys: vec![(0, vec![[0.; 6]; 4])],
    };
    l.masks.push(mask.clone());
    assert!(MattePass::RepairInner.project(std::slice::from_ref(&l)));
    l.literal.fx_channels.extend(["vector_rect_measured", "vector_rect_approximate"]);
    assert!(!MattePass::RepairInner.project(std::slice::from_ref(&l)));
    let pair = [l, tests::child()];
    assert!(MattePass::RepairInner.project(&pair));
    let [mut l, _] = pair;
    l.masks.push(super::masks::Mask { mode: "subtract", ..mask });
    assert!(MattePass::RepairInner.project(&[l]));
}

fn visit(
    p: &craft_aep::Project<'_, '_>,
    comps: &Index<'_, '_>,
    id: u32,
    seen: &mut HashSet<u32>,
    depth: usize,
    scope: Scope,
    matte_pass: MattePass,
) -> Result<Vec<Layer>, R> {
    // Reject repeated instances too: one author binding must not silently
    // edit just one copy of a shared composition.
    if depth > 8 || !seen.insert(id) {
        return Err(R::Graph);
    }
    let comp = comps.get(&id).ok_or(R::Graph)?;
    let h = comp.header().ok_or(R::Graph)?;
    let duration = scope.duration;
    let mut out = vec![];
    let mut ids = HashSet::new();
    for layer in comp.layers() {
        let info = layer.header().ok_or(R::LayerHeader)?;
        if !ids.insert(info.id) || ids.len() > 128 {
            return Err(R::LayerLimit);
        }
        if scope.path.is_some_and(|path| path.get(depth) != Some(&info.id)) || !info.is_enabled() || info.is_guide() {
            continue;
        }
        let first = out.len();
        // Only an explicitly selected partial leaf can be a solid. Normal
        // composition traversal still requires an actual nested composition.
        if info.layer_type != LayerType::Av || scope.path.is_some_and(|path| path.len() == depth + 1) {
            let mut value = layers::convert(p, layer, &h, duration, scope.path.is_some(), scope.dependent, scope.shape_group)?;
            value.composition = id;
            out.push(value);
        } else {
            let partial = scope.path.is_some();
            let mut window = layers::check(layer, duration, h.time_base.timescale, partial)?;
            if partial {
                window = window.with_remap(layer, h.time_base.timescale)?;
            }
            let nested_masks = if layer.mask_atoms().is_empty() {
                vec![]
            } else if partial {
                super::masks::read(layer, &h, window.delay)?.0
            } else {
                return Err(R::Mask);
            };
            let child = info.source_id.ok_or(R::Source)?;
            let nested = comps.get(&child).ok_or(R::Source)?;
            let nh = nested.header().ok_or(R::Graph)?;
            let mut scan = if partial {
                super::literal::parent(layer, &h, false)?
            } else {
                super::literal::scan(layer, false, false, false, &h).ok_or(R::Expression)?
            };
            if partial {
                super::controllers::apply(p, layer, &h, &mut scan, super::controllers::Scope::Layer);
            }
            if let Some(expr) = scan.remap.take()
                && window
                    .remap_expression(expr, h.time_base.timescale, nested.duration_ratio().ok_or(R::TimingSource)?, h.time_base.frame_duration)
                    .is_err()
            {
                scan.projected = (scan.projected & !1) | 64;
                scan.omit_remap();
            }
            if nh.time_base.timescale != h.time_base.timescale
                || !covers(nested.duration_ratio().ok_or(R::TimingSource)?, window.source)
                || nh.pixel_aspect.num != nh.pixel_aspect.den
            {
                return Err(R::TimingSource);
            }
            if scope.path.is_none() && !layer.effects().is_empty() {
                return Err(R::Effect);
            }
            let t = layer.transform(h.width.into(), h.height.into()).ok_or(R::NestedTransform)?;
            let mut extra = sampled::Extra::read(layer, &t, [nh.width.into(), nh.height.into()], h.time_base.timescale, window.delay)?;
            if !partial && !extra.anchors.is_empty() {
                return Err(R::TransformAnchor);
            }
            if !partial && (!extra.angles.is_empty() || t.rotation_degrees.value != 0.) {
                return Err(R::TransformRotation);
            }
            if t.opacity_percent.source == ValueSource::Unreadable
                || !(0.0..=100.).contains(&t.opacity_percent.value)
                || (!partial && (t.opacity_percent.source == ValueSource::Keyframed || t.opacity_percent.value != 100.))
            {
                return Err(R::TransformOpacity);
            }
            let layers::Axes { width, mut widths, mut keys } = layers::axes(layer, &t, partial)?;
            let mut positions =
                layers::linear_keys(layer, t.position.source, "ADBE Position", |v| Some([*v.first()?, *v.get(1)?])).ok_or(R::TransformPosition)?;
            let mut authored_fades = layers::linear_keys(layer, t.opacity_percent.source, "ADBE Opacity", |v| {
                v.first().filter(|x| (0.0..=1.).contains(*x)).map(|x| x * 100.)
            })
            .ok_or(R::TransformOpacity)?;
            let channels = if partial && scan.position.is_empty() {
                layers::position_count(layer, h.time_base.timescale, &mut positions)
            } else {
                usize::from(!positions.is_empty())
            };
            timing::shift(layer, h.time_base.timescale, window.delay, &mut [&mut widths, &mut keys, &mut authored_fades], &mut positions)?;
            let accounted =
                usize::from(!keys.is_empty()) + channels + usize::from(!authored_fades.is_empty()) + usize::from(window.remap) + extra.animated();
            if scan.animated < accounted || (!partial && scan.animated != accounted) {
                return Err(R::TransformChannels);
            }
            let layers::Axes { width, widths, keys } = layers::expression_axes(&scan, layers::Axes { width, widths, keys });
            let rotation = parent::expression_angles(&scan, &mut extra, t.rotation_degrees.value, &h)?;
            let inherited = scan.opacity.or_else(|| authored_fades.first().map(|k| k.1)).unwrap_or(t.opacity_percent.value);
            let uses_expression_fades = authored_fades.is_empty();
            let mut fades = if uses_expression_fades { scan.opacity_keys.clone() } else { authored_fades };
            if scan.opacity_rate != 0. {
                if !super::formula::zero_clock(&h) || duration.den <= 0 {
                    return Err(R::ParentExpression);
                }
                let ticks = i128::from(duration.num) * i128::from(h.time_base.timescale);
                let den = i128::from(duration.den);
                if ticks <= 0 || ticks % den != 0 {
                    return Err(R::ParentExpression);
                }
                let end = i32::try_from(ticks / den).map_err(|_| R::ParentExpression)?;
                let last = inherited + scan.opacity_rate * f64::from(end) / f64::from(h.time_base.timescale);
                if !(0.0..=100.).contains(&last) {
                    return Err(R::ParentExpression);
                }
                fades.extend([(0, inherited), (end, last)]);
            }
            let mut origin = t.position.value;
            if let Some(k) = positions.first() {
                origin = [k.1[0], k.1[1], 0.];
            }
            if let Some(first) = scan.position.first() {
                origin = [first.1[0], first.1[1], 0.];
                positions.clone_from(&scan.position);
            }
            let a = t.anchor_px(nh.width.into(), nh.height.into());
            let child_scope = Scope { duration: window.source, ..scope };
            let blur = if partial { spatial::box_blur(p, layer, &h, window.delay, [nh.width, nh.height]) } else { Ok(None) };
            for mut l in visit(p, comps, child, seen, depth + 1, child_scope, matte_pass)? {
                window.apply(&mut l, h.time_base.frame_duration)?;
                if !nested_masks.is_empty() {
                    attach_nested(&mut l, &nested_masks, [h.width, h.height], [nh.width, nh.height], h.time_base.frame_duration)?;
                }
                // A path layer may inherit a keyed controller evaluated on
                // its own precomposition clock. Retain stored fades when
                // that formula cannot be projected in partial mode.
                let mut projected_fades = None;
                if partial
                    && l.literal.fx_channels.contains("vector_plate")
                    && scan.skipped_parent_expression
                    && scan.omitted_channels().contains(&"opacity")
                    && !(scan.opacity.is_some() && scan.projected & 2 != 0 && uses_expression_fades)
                    && let Some(craft_aep::PropNode::Property(prop)) =
                        layer.properties().and_then(|g| g.find(&["ADBE Transform Group", "ADBE Opacity"]))
                    && prop.expression_enabled() == Some(true)
                {
                    let mut tags = vec![];
                    projected_fades = super::controllers::group_opacity(p, layer, &h, prop, window.delay, &mut tags)
                        .or_else(|| super::controllers::vector_opacity(p, layer, &h, prop, &mut tags));
                    l.literal.fx_channels.extend(tags);
                    if let Some(keys) = &mut projected_fades {
                        for (_, v) in keys {
                            *v *= 100.;
                        }
                        l.literal.fx_channels.insert("vector_opacity_projected");
                    } else {
                        l.literal.fx_channels.insert("vector_opacity_stored");
                    }
                }
                let fades = projected_fades.as_ref().unwrap_or(&fades);
                let inherited = projected_fades.as_ref().and_then(|k| k.first()).map_or(inherited, |k| k.1);
                // An opacity formula rejected by the literal parser may have
                // been resolved by a published controller. Check each parent
                // separately before the flattened channel flags are merged.
                if partial
                    && matches!(l.content, super::Content::Rectangle { .. })
                    && scan.skipped_parent_expression
                    && scan.omitted_channels().contains(&"opacity")
                {
                    l.literal.fx_channels.insert(
                        if projected_fades.is_some() || (scan.opacity.is_some() && scan.projected & 2 != 0 && uses_expression_fades) {
                            "solid_parent_opacity_projected"
                        } else {
                            "solid_parent_opacity_unresolved"
                        },
                    );
                }
                l.literal.inherit(&scan, scan.animated > accounted, partial && info.is_auto_oriented(), partial && !layer.effects().is_empty());
                if partial {
                    l.retain_group(id, info.id, inherited, fades);
                }
                let m = sampled::Motion {
                    anchor: a,
                    anchors: &extra.anchors,
                    origin,
                    positions: &positions,
                    scale: keys.first().map_or(t.scale_percent.value[1], |k| k.1),
                    scales: &keys,
                    width,
                    widths: &widths,
                    rotation,
                    rotations: &extra.angles,
                    opacity: inherited,
                    fades,
                };
                if partial && spatial::capture(&mut l, &m, &nested_masks, [h.width, h.height], [nh.width, nh.height]).is_none() {
                    spatial::fallback(&mut l);
                }
                spatial::attach_blur(&mut l, &blur);
                if partial && m.needs_samples(&l) {
                    m.apply(&mut l, h.time_base, duration)?;
                } else {
                    inherit_opacity(&mut l, inherited, fades).ok_or(R::TransformOpacity)?;
                    project(&mut l, a, origin, m.scale, &keys).ok_or(R::TransformScale)?;
                    if m.rotation != 0. {
                        parent::rotate(&mut l, origin, m.rotation).ok_or(R::TransformRotation)?;
                    }
                    translate(&mut l, origin, &positions).ok_or(R::TransformPosition)?;
                }
                out.push(l);
            }
        }
        if scope.path.is_some() {
            layers::color::project(p, comps, id, layer, &h, &mut out[first..]);
            let tags = super::matte::effect_channels(p, layer, false);
            for item in &mut out[first..] {
                item.literal.fx_channels.extend(&tags);
            }
        }
        if let Some(pid) = info.parent_id {
            parent::apply(p, comp, &h, duration, info.id, pid, &mut out[first..])?;
        }
        if scope.path.is_some() && layer.track_matte().is_some() {
            let resolve_matte = matte_pass.project(&out[first..]);
            super::matte::apply(p, comp, layer, &h, duration, &mut out[first..], resolve_matte)?;
        }
        if out.len() > 64 {
            return Err(R::LayerLimit);
        }
    }
    Ok(out)
}

// A precomp mask is in its source canvas before the precomp transform.
// Pull it back through the child's static transform. Never flatten an
// additive group over an existing group: that would uncover hidden pixels.
fn attach_nested(l: &mut Layer, masks: &[super::masks::Mask], canvas: [u16; 2], source: [u16; 2], frame: u32) -> Result<(), R> {
    let moving = !l.positions.is_empty()
        || !l.keys.is_empty()
        || !l.rotations.is_empty()
        || !l.horizontal_keys().is_empty()
        || !l.grid_shear_keys().is_empty()
        || l.horizontal_scale().is_some_and(|v| v != l.scale);
    if (!moving && l.scale.abs() < 0.01) || masks.len() + l.masks.len() > 16 || canvas.contains(&0) {
        return Err(R::Mask);
    }
    let prior = l.masks.len() > usize::from(l.literal.fx_channels.contains("vector_plate"));
    if prior && (masks.len() != 1 || masks[0].mode != "add") {
        return Err(R::Mask);
    }
    let mut budget = 8192usize;
    for mut mask in masks.iter().cloned() {
        if prior {
            mask.mode = "intersect";
        }
        let ratios = [f64::from(source[0]) / f64::from(canvas[0]), f64::from(source[1]) / f64::from(canvas[1])];
        if moving {
            project_moving_mask(l, &mut mask, ratios, frame, &mut budget)?;
            l.masks.push(mask);
            continue;
        }
        for (_, path) in &mut mask.keys {
            for v in path {
                inverse_vertex(v, ratios, l.position, l.rotation, l.scale)?;
            }
        }
        let scale = 100. / l.scale.abs();
        mask.feather *= scale;
        mask.expansion *= scale;
        for (_, [_, f, e]) in &mut mask.edges {
            *f *= scale;
            *e *= scale;
        }
        l.masks.push(mask);
    }
    l.literal.fx_channels.insert("nested_mask_projected");
    Ok(())
}
// Keep a legacy inverse projection for every supported moving child.
// The native group still samples the original path in the parent clock.
// Sample inverse transforms at authored times and frame boundaries.
// Reject singular transforms and mismatched topology.
fn project_moving_mask(l: &Layer, mask: &mut super::masks::Mask, ratio: [f64; 2], frame: u32, budget: &mut usize) -> Result<(), R> {
    use super::masks::{interpolate, mix};
    let count = mask.keys.first().ok_or(R::Mask)?.1.len();
    if count < 2 || frame == 0 || mask.keys.iter().any(|(_, v)| v.len() != count) {
        return Err(R::Mask);
    }
    let mut times: Vec<_> = mask
        .keys
        .iter()
        .map(|k| k.0)
        .chain(mask.edges.iter().map(|k| k.0))
        .chain(l.positions.iter().map(|k| k.0))
        .chain(l.keys.iter().chain(&l.rotations).chain(l.horizontal_keys()).chain(l.grid_shear_keys()).map(|k| k.0))
        .collect();
    let first = i64::from(*times.iter().min().ok_or(R::Mask)?);
    let end = i64::from(*times.iter().max().ok_or(R::Mask)?);
    let step = i64::from(frame);
    if (end - first) / step > 512 {
        return Err(R::Mask);
    }
    times.extend((first.div_euclid(step)..=end.div_euclid(step)).filter_map(|n| i32::try_from(n * step).ok()));
    times.sort_unstable();
    times.dedup();
    if times.len() > 512 {
        return Err(R::Mask);
    }
    *budget = budget.checked_sub(count * times.len()).ok_or(R::Mask)?;
    let mut keys = Vec::new();
    let mut edges = Vec::new();
    for t in times {
        let scalar = |v: &[(i32, f64)], base| interpolate(v, t, |a, b, k| a + (b - a) * k).unwrap_or(base);
        let pos = interpolate(&l.positions, t, mix).unwrap_or(l.position);
        let angle = scalar(&l.rotations, l.rotation);
        let sy = scalar(&l.keys, l.scale);
        let skew = scalar(l.grid_shear_keys(), 0.);
        let sx = scalar(l.horizontal_keys(), l.horizontal_scale().unwrap_or(sy));
        if ![sx, sy].iter().all(|v| (0.01..=100000.).contains(&v.abs())) {
            return Err(R::Mask);
        }
        let mut vertices = interpolate(&mask.keys, t, |a, b, k| a.iter().zip(b).map(|(x, y)| mix(x, y, k)).collect()).ok_or(R::Mask)?;
        for v in &mut vertices {
            inverse_vertex(v, ratio, pos, angle, sy)?;
            for i in [0, 2, 4] {
                v[i] = v[i] * sy / sx - skew * v[i + 1];
                if v[i].abs() > 100000. {
                    return Err(R::Mask);
                }
            }
        }
        let (o, f, e) = mask.sample_edges(t);
        if sx.abs() != sy.abs() && (f != 0. || e != 0.) {
            return Err(R::Mask);
        }
        edges.push((t, [o, f * 100. / sy.abs(), e * 100. / sy.abs()]));
        keys.push((t, vertices));
    }
    mask.keys = keys;
    mask.edges = edges;
    Ok(())
}

fn inverse_vertex(v: &mut [f64; 6], ratio: [f64; 2], position: [f64; 2], angle: f64, scale: f64) -> Result<(), R> {
    let (s, c) = angle.to_radians().sin_cos();
    for i in [0, 2, 4] {
        let x = v[i] * ratio[0] - if i == 0 { position[0] } else { 0. };
        let y = v[i + 1] * ratio[1] - if i == 0 { position[1] } else { 0. };
        v[i] = (c * x + s * y) * 100. / scale;
        v[i + 1] = (c * y - s * x) * 100. / scale;
    }
    if v.iter().any(|x| !x.is_finite() || x.abs() > 100000.) {
        return Err(R::Mask);
    }
    Ok(())
}
#[test]
fn nested_mask_unwinds_child_transform_without_moving_handles() -> Result<(), R> {
    let mut v = [24., 28., 4., 2., -2., 6.];
    inverse_vertex(&mut v, [0.5, 1.], [10., 20.], 90., 200.)?;
    for (x, expected) in v.into_iter().zip([4., -1., 1., -1., 3., 0.5]) {
        assert!((x - expected).abs() < 1e-9);
    }
    Ok(())
}

// Only a single visible path is being recovered here. Two concurrent
// opacity curves multiply into a nonlinear function, which we cannot flatten.
pub(super) fn inherit_opacity(l: &mut Layer, parent: f64, keys: &[(i32, f64)]) -> Option<()> {
    if parent == 100. && keys.is_empty() {
        return Some(());
    }
    let base = l.opacity;
    if keys.is_empty() {
        for (_, v) in &mut l.opacities {
            *v *= parent / 100.;
        }
    } else {
        if !l.opacities.is_empty() {
            return None;
        }
        l.opacities = keys.iter().map(|(t, v)| (*t, base * (v / 100.))).collect();
    }
    l.opacity *= parent / 100.;
    l.literal.opacity = Some(l.opacity);
    Some(())
}

type PositionKey = (i32, [f64; 2]);

// Apply the effect before the layer transform. A changing scale also
// moves the local origin when the effect pivot is away from zero.
pub(super) fn effect_scale(l: &mut Layer, pivot: [f64; 2], keys: Vec<(i32, f64)>, h: &CompHeader, duration: Rational) -> Result<(), R> {
    let pos = std::mem::take(&mut l.positions);
    let rotations = std::mem::take(&mut l.rotations);
    let widths = std::mem::take(&mut l.literal.width_keys);
    let scales = std::mem::replace(&mut l.keys, keys);
    let [x, y] = l.position;
    let motion = sampled::Motion {
        origin: [x, y, 0.],
        positions: &pos,
        anchor: [0.; 3],
        anchors: &[],
        scale: std::mem::replace(&mut l.scale, l.keys[0].1),
        scales: &scales,
        width: l.literal.width.take(),
        widths: &widths,
        rotation: std::mem::take(&mut l.rotation),
        rotations: &rotations,
        opacity: 100.,
        fades: &[],
    };
    l.positions = l.keys.iter().map(|(t, s)| (*t, pivot.map(|p| p * (1. - s / 100.)))).collect();
    l.position = l.positions[0].1;
    motion.apply(l, h.time_base, duration)
}

// Text is placed at the text origin. Project that origin using the same
// transform as a child at (0,0), without changing the authored style.
pub(super) fn anchor_text(l: &mut Layer, anchor: [f64; 3], anchors: &[PositionKey], clock: craft_aep::TimeBase, duration: Rational) -> Result<(), R> {
    let pos = std::mem::take(&mut l.positions);
    let scales = std::mem::take(&mut l.keys);
    let widths = std::mem::take(&mut l.literal.width_keys);
    let rotations = std::mem::take(&mut l.rotations);
    let [x, y] = std::mem::take(&mut l.position);
    let motion = sampled::Motion {
        origin: [x, y, 0.],
        positions: &pos,
        anchor,
        anchors,
        scale: std::mem::replace(&mut l.scale, 100.),
        scales: &scales,
        width: l.literal.width.take(),
        widths: &widths,
        rotation: std::mem::take(&mut l.rotation),
        rotations: &rotations,
        opacity: 100.,
        fades: &[],
    };
    motion.apply(l, clock, duration)?;
    // Subsequent edits to rotation would change the projected origin.
    l.literal.rotation = Some(l.rotation);
    Ok(())
}

// A sum of linear motions is linear between any two consecutive breakpoints
// of either curve. The scale projection already included the static origin.
fn translate(l: &mut Layer, origin: [f64; 3], parent: &[PositionKey]) -> Option<()> {
    if parent.is_empty() {
        return Some(());
    }
    let mut times = parent.iter().chain(&l.positions).map(|k| k.0).collect::<Vec<_>>();
    times.sort_unstable();
    times.dedup();
    if times.len() > 512 {
        return None;
    }
    let sample = |curve: &[PositionKey], t: i32, default: [f64; 2]| {
        let i = curve.partition_point(|k| k.0 < t);
        match (curve.get(..i)?.last(), curve.get(i)) {
            (None, None) => Some(default),
            (Some(k), None) | (None, Some(k)) => Some(k.1),
            (Some((a, p)), Some((b, q))) => {
                let f = (f64::from(t) - f64::from(*a)) / (f64::from(*b) - f64::from(*a));
                Some([p[0] + (q[0] - p[0]) * f, p[1] + (q[1] - p[1]) * f])
            }
        }
    };
    let mut out = Vec::with_capacity(times.len());
    for t in times {
        let base = sample(&l.positions, t, l.position)?;
        let p = sample(parent, t, [origin[0], origin[1]])?;
        let xy = [base[0] + p[0] - origin[0], base[1] + p[1] - origin[1]];
        if !xy.iter().all(|v| v.abs() <= 100_000.) {
            return None;
        }
        out.push((t, xy));
    }
    l.position = out.first()?.1;
    l.positions = out;
    Some(())
}

/// A static child point follows the parent's scale around its source-space
/// anchor. Both the resulting position and size are linear on each interval.
fn project(l: &mut Layer, anchor: [f64; 3], origin: [f64; 3], percent: f64, keys: &[(i32, f64)]) -> Option<()> {
    let point = |mut pos: [f64; 2], scale: f64| {
        for (i, x) in pos.iter_mut().enumerate() {
            *x = (*x - anchor[i]) * (scale / 100.) + origin[i];
            if !x.is_finite() || x.abs() > 100_000. {
                return None;
            }
        }
        Some(pos)
    };
    let size = |v: f64, scale: f64| {
        let result = v * (scale / 100.);
        (0.0..=1000.).contains(&result).then_some(result)
    };
    // Repeated identical keys describe an exact constant on every interval.
    // Preserve a moving child when the parent was keyed without changing scale.
    if keys.iter().all(|&(_, v)| v == percent) {
        if keys.is_empty() && !(0.1..=1000.).contains(&percent) {
            return None;
        }
        for (_, pt) in &mut l.positions {
            *pt = point(*pt, percent)?;
        }
        for (_, v) in &mut l.keys {
            *v = size(*v, percent)?;
        }
    } else {
        // Multiplying two varying curves can yield a quadratic. Never
        // approximate it with a line between the endpoints.
        if l.keys.iter().any(|&(_, v)| v != l.scale) || l.positions.iter().any(|&(_, p)| p != l.position) {
            return None;
        }
        l.keys.clear();
        l.positions.clear();
        for &(time, v) in keys {
            l.positions.push((time, point(l.position, v)?));
            l.keys.push((time, size(l.scale, v)?));
        }
    }
    l.position = point(l.position, percent)?;
    l.scale = size(l.scale, percent)?;
    Some(())
}

#[cfg(test)]
mod tests {
    use super::{Layer, project};
    use crate::composition::Content;

    #[test]
    fn decimal_ntsc_clock_matches_240_frames() {
        let base = craft_aep::TimeBase { timescale: 23976, frame_duration: 800 };
        let full = craft_aep::Rational { num: 192000, den: 23976 };
        let declared = crate::Ratio { numerator: 8008, denominator: 1000 };
        let rate = crate::Ratio { numerator: 30000, denominator: 1001 };
        assert_eq!(super::ntsc(base, full, &declared, &rate), Ok((1001, 24000000)));
    }

    #[test]
    fn exact_coverage_requires_the_last_tick_and_valid_denominators() {
        use craft_aep::Rational;
        let interval = Rational { num: 5, den: 2 };
        assert!(super::covers(Rational { num: 76800, den: 30720 }, interval));
        assert!(super::covers(Rational { num: 153600, den: 30720 }, interval));
        assert!(!super::covers(Rational { num: 76799, den: 30720 }, interval));
        assert!(!super::covers(Rational { num: 1, den: 0 }, interval));
        assert!(!super::covers(interval, Rational { num: 0, den: 1 }));
    }

    pub(super) fn child() -> Layer {
        Layer {
            masks: vec![],
            matte_loss: vec![],
            literal: Default::default(),
            composition: 2,
            alignment: 1,
            positions: vec![],
            rotations: vec![],
            opacities: vec![],
            id: 17,
            position: [1100., 500.],
            opacity: 100.,
            rotation: 0.,
            scale: 80.,
            keys: vec![],
            content: Content::Rectangle { size: [100., 80.], fill: [1.; 4], stroke: [1.; 4], width: 2. },
        }
    }

    #[test]
    fn child_moves_under_stationary_nested_mask() -> Result<(), super::R> {
        let mut l = child();
        l.positions = vec![(0, [0., 0.]), (10, [10., 0.])];
        l.keys = vec![(0, 100.), (10, 50.)];
        let mut mask = super::super::masks::Mask {
            mode: "add",
            inverted: false,
            opacity: 1.,
            feather: 2.,
            expansion: 0.,
            keys: vec![(0, vec![[20., 0., 0., 0., 0., 0.]; 3])],
            edges: vec![],
        };
        assert!(l.grid().is_none());
        super::attach_nested(&mut l, std::slice::from_ref(&mask), [100, 100], [100, 100], 5)?;
        assert_eq!(l.masks.last().unwrap().keys[1].1[0][0], 20.);
        super::project_moving_mask(&l, &mut mask, [1., 1.], 5, &mut 30)?;
        assert_eq!(mask.keys[1].1[0][0], 20.);
        assert_eq!(mask.edges[2].1[1], 4.);
        assert!(super::project_moving_mask(&l, &mut mask, [1., 1.], 5, &mut 8).is_err());
        Ok(())
    }
    #[test]
    fn keyed_anchor_projects_text_origin_before_ancestor_motion() {
        let mut l = child();
        l.rotation = 90.;
        l.literal.width = Some(200.);
        let clock = craft_aep::TimeBase { timescale: 10, frame_duration: 5 };
        let duration = craft_aep::Rational { num: 1, den: 1 };
        assert_eq!(super::anchor_text(&mut l, [0.; 3], &[(0, [0., 0.]), (10, [10., 10.])], clock, duration), Ok(()));
        assert_eq!(l.positions, [(0, [1100., 500.]), (5, [1104., 490.]), (10, [1108., 480.])]);
        assert_eq!((l.rotation, l.scale, l.horizontal_scale()), (90., 80., Some(200.)));
    }

    #[test]
    fn signed_scale_swaps_axes_and_rejects_shear() {
        let motion = super::sampled::Motion {
            anchor: [960., 540., 0.],
            anchors: &[],
            origin: [960., 540., 0.],
            positions: &[],
            scale: 50.,
            scales: &[],
            width: Some(200.),
            widths: &[],
            rotation: 0.,
            rotations: &[],
            opacity: 100.,
            fades: &[],
        };
        let clock = craft_aep::TimeBase { timescale: 10, frame_duration: 1 };
        let duration = craft_aep::Rational { num: 90, den: 1 };
        let mut l = child();
        assert_eq!(motion.apply(&mut l, clock, duration), Ok(()));
        assert_eq!(l.position, [1240., 520.]);
        assert_eq!((l.horizontal_scale(), l.scale), (Some(160.), 40.));
        assert!(l.positions.is_empty());
        let mut l = child();
        l.rotation = 90.;
        assert_eq!(motion.apply(&mut l, clock, duration), Ok(()));
        assert_eq!((l.horizontal_scale(), l.scale), (Some(40.), 160.));
        let mut l = child();
        l.rotation = 45.;
        assert_eq!(motion.apply(&mut l, clock, duration), Err(super::R::ScaleShear));
        let mut wide = child();
        wide.literal.width = Some(40.);
        wide.literal.width_keys = vec![(0, 40.), (900, 60.)];
        assert_eq!(motion.apply(&mut wide, clock, duration), Ok(()));
        assert_eq!(wide.horizontal_keys(), &[(0, 80.), (900, 120.)]);
        let mirror = super::sampled::Motion { width: Some(-50.), ..motion };
        assert_eq!(mirror.apply(&mut l, clock, duration), Ok(()));
        assert_eq!((l.horizontal_scale(), l.scale, l.rotation), (Some(-40.), 40., -45.));
    }

    #[test]
    fn grid_preview_preserves_area_center_and_rotating_horizontal_axis() -> Result<(), super::R> {
        let mut l = child();
        l.rotation = 45.;
        l.rotations = vec![(0, 45.), (10, 135.)];
        l.literal.grid = Some(craft_aep::Grid { anchor: [0.; 2], cell: [20.; 2], border: 1., rgba: [1.; 4] });
        let motion = super::sampled::Motion {
            anchor: [960., 540., 0.],
            anchors: &[],
            origin: [960., 540., 0.],
            positions: &[],
            scale: 50.,
            scales: &[],
            width: Some(200.),
            widths: &[],
            rotation: 0.,
            rotations: &[],
            opacity: 100.,
            fades: &[],
        };
        let clock = craft_aep::TimeBase { timescale: 10, frame_duration: 5 };
        motion.apply(&mut l, clock, craft_aep::Rational { num: 1, den: 1 })?;
        assert_eq!(l.position, [1240., 520.]);
        assert!(l.literal.fx_channels.contains("grid_shear_projected"));
        assert_eq!(l.horizontal_keys().len(), 3);
        for (i, turn) in [45_f64, 90., 135.].into_iter().enumerate() {
            let (s, c) = l.rotations[i].1.to_radians().sin_cos();
            let width = l.horizontal_keys()[i].1;
            let skew = l.grid_shear_keys()[i].1;
            let height = l.keys[i].1;
            assert!((width * c * skew - height * s + 160. * turn.to_radians().sin()).abs() < 1e-8);
            assert!((width * s * skew + height * c - 40. * turn.to_radians().cos()).abs() < 1e-8);
            assert!((width * c - 160. * turn.to_radians().cos()).abs() < 1e-8);
            assert!((width * s - 40. * turn.to_radians().sin()).abs() < 1e-8);
            assert!((width * l.keys[i].1 - 6400.).abs() < 1e-8);
        }
        Ok(())
    }

    #[test]
    fn simultaneous_motion_samples_frame_grid_and_authored_boundaries() {
        use craft_aep::{Rational, TimeBase};
        let mut l = child();
        l.positions = vec![(0, l.position), (10, [1140., 500.])];
        l.keys = vec![(0, 80.), (10, 40.)];
        l.rotations = vec![(0, 0.), (10, 40.)];
        l.opacities = vec![(0, 100.), (10, 60.)];
        let motion = super::sampled::Motion {
            origin: [100., 200., 0.],
            positions: &[(0, [100., 200.]), (3, [100., 200.])],
            anchor: [960., 540., 0.],
            anchors: &[(0, [960., 540.]), (10, [1000., 540.])],
            scale: 100.,
            scales: &[(0, 100.), (10, 50.)],
            width: None,
            widths: &[],
            rotation: 0.,
            rotations: &[(0, 0.), (10, 180.)],
            opacity: 100.,
            fades: &[(0, 100.), (10, 20.)],
        };
        let clock = TimeBase { timescale: 10, frame_duration: 5 };
        assert!(motion.needs_samples(&l));
        assert_eq!(motion.apply(&mut l, clock, Rational { num: 999, den: 1 }), Err(super::R::TransformSamples));
        assert_eq!(motion.apply(&mut l, clock, Rational { num: 1, den: 1 }), Ok(()));
        assert_eq!(l.positions.iter().map(|k| k.0).collect::<Vec<_>>(), [0, 3, 5, 10]);
        let [x, y] = l.positions[2].1;
        assert!((x - 130.).abs() < 1e-8 && (y - 305.).abs() < 1e-8);
        assert_eq!(l.keys[2], (5, 45.));
        assert_eq!(l.rotations[2], (5, 110.));
        assert_eq!(l.opacities[2], (5, 48.));
    }

    #[test]
    fn static_parent_rotation_turns_the_translated_child_about_parent_origin() {
        let mut l = child();
        l.positions = vec![(0, l.position), (20, [1000., 540.])];
        assert!(super::parent::rotate(&mut l, [960., 540., 0.], 90.).is_some());
        assert_eq!(l.position, [1000., 680.]);
        assert_eq!(l.positions[1].1, [960., 580.]);
        assert_eq!(l.rotation, 90.);
        assert_eq!(l.literal.rotation, Some(90.));
    }

    #[test]
    fn parent_scale_moves_off_axis_children_and_survives_an_outer_transform() {
        let mut l = child();
        let keys = [(0, 50.), (40, 100.), (60, 0.)];
        assert!(project(&mut l, [960., 540., 0.], [400., 300., 0.], 50., &keys).is_some());
        assert_eq!(l.position, [470., 280.]);
        assert_eq!(l.scale, 40.);
        assert_eq!(l.positions, [(0, [470., 280.]), (40, [540., 260.]), (60, [400., 300.])]);
        assert!(project(&mut l, [400., 300., 0.], [0.; 3], 200., &[]).is_some());
        assert_eq!(l.positions, [(0, [140., -40.]), (40, [280., -80.]), (60, [0., 0.])]);
        assert_eq!(l.keys, [(0, 80.), (40, 160.), (60, 0.)]);
        assert_eq!((l.composition, l.id), (2, 17));
    }

    #[test]
    fn nested_fades_multiply_once_and_reject_nonlinear_products() {
        let mut l = child();
        l.opacity = 60.;
        assert!(super::inherit_opacity(&mut l, 0., &[(0, 0.), (50, 50.)]).is_some());
        assert!(super::inherit_opacity(&mut l, 50., &[]).is_some());
        assert_eq!(l.opacities, [(0, 0.), (50, 15.)]);
        assert!(super::inherit_opacity(&mut l, 0., &[(0, 0.), (50, 100.)]).is_none());
    }
    #[test]
    fn constant_linear_keys_at_either_level_preserve_the_other_curve() {
        let mut l = child();
        l.keys = vec![(0, 80.), (512, 80.)];
        l.positions = vec![(0, l.position), (512, l.position)];
        let anchor = [960., 540., 0.];
        assert!(project(&mut l, anchor, anchor, 100., &[(0, 100.), (152576, 50.)]).is_some());
        assert_eq!(l.keys, [(0, 80.), (152576, 40.)]);
        assert_eq!(l.positions, [(0, [1100., 500.]), (152576, [1030., 520.])]);
        assert!(project(&mut l, anchor, anchor, 50., &[(0, 50.), (512, 50.)]).is_some());
        assert_eq!(l.keys, [(0, 40.), (152576, 20.)]);
        assert_eq!(l.positions, [(0, [1030., 520.]), (152576, [995., 530.])]);
    }

    #[test]
    fn nested_translation_uses_both_key_grids_and_holds_endpoints() {
        let mut l = child();
        l.positions = vec![(0, [100., 10.]), (20, [140., 30.])];
        assert!(super::translate(&mut l, [50., 10., 0.], &[(10, [50., 10.]), (30, [70., 0.])]).is_some());
        assert_eq!(l.positions, [(0, [100., 10.]), (10, [120., 20.]), (20, [150., 25.]), (30, [160., 20.])]);
        assert!(super::translate(&mut l, [0.; 3], &[(0, [100_000., 0.])]).is_none());
    }

    #[test]
    fn parent_scale_rejects_curve_products_and_out_of_bounds_results() {
        let apply = |child: &mut Layer| project(child, [0.; 3], [0.; 3], 100., &[(0, 100.), (60, 200.)]);
        let mut l = child();
        l.keys.push((40, 100.));
        assert!(apply(&mut l).is_none());
        l.keys.clear();
        l.positions.push((50, [400., 200.]));
        assert!(apply(&mut l).is_none());
        l.positions.clear();
        l.scale = 501.;
        assert!(apply(&mut l).is_none());
        let mut l = child();
        l.position = [0., -50001.];
        assert!(apply(&mut l).is_none());
    }
}
