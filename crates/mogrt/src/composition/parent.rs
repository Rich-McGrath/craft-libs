//! Same-composition 2D parenting, limited to partial text recovery.
//! A parent's image, eye switch, opacity and effects do not composite
//! with the child. Only the parent's spatial transform is inherited.
use super::{Layer, R, layers, project, translate};
use craft_aep::{Comp, CompHeader, LayerType, Project, ValueSource};
use std::collections::{HashMap, HashSet};

pub(super) fn expression_angles(
    scan: &super::super::literal::Inspection,
    extra: &mut super::sampled::Extra,
    base: f64,
    h: &CompHeader,
) -> Result<f64, R> {
    let Some(a) = scan.rotation else { return Ok(base) };
    if scan.rotation_rate != 0. {
        if !super::super::formula::zero_clock(h) || h.time_base.timescale == 0 {
            return Err(R::ParentExpression);
        }
        let tick = i32::try_from(h.duration_units).map_err(|_| R::ParentExpression)?;
        let last = a + scan.rotation_rate * f64::from(tick) / f64::from(h.time_base.timescale);
        if tick <= 0 || last.abs() > 100_000. {
            return Err(R::ParentExpression);
        }
        extra.angles = vec![(0, a), (tick, last)];
    } else {
        extra.angles.clone_from(&scan.rotation_keys);
    }
    Ok(a)
}

pub(in crate::composition) fn apply<'f, 'a>(
    p: &Project<'f, 'a>,
    comp: &Comp<'f, 'a>,
    h: &CompHeader,
    duration: craft_aep::Rational,
    child: u32,
    mut id: u32,
    output: &mut [Layer],
) -> Result<(), R> {
    let mut index = HashMap::new();
    for l in comp.layers() {
        if index.len() >= 128 || index.insert(l.header().ok_or(R::LayerHeader)?.id, l).is_some() {
            return Err(R::LayerLimit);
        }
    }
    let mut seen = HashSet::from([child]);
    loop {
        if !seen.insert(id) {
            return Err(R::ParentCycle);
        }
        if seen.len() > 9 {
            return Err(R::ParentDepth);
        }
        let l = *index.get(&id).ok_or(R::ParentMissing)?;
        let info = l.header().ok_or(R::LayerHeader)?;
        if info.is_three_d() {
            return Err(R::Parent3D);
        }
        if info.is_adjustment() {
            return Err(R::Adjustment);
        }
        let t = l.transform(h.width.into(), h.height.into()).ok_or(R::ParentTransform)?;
        let units = match info.layer_type {
            LayerType::Av if t.anchor_fraction.source != ValueSource::Keyframed && t.anchor_fraction.value[..2] == [0., 0.] => [1., 1.],
            LayerType::Av => {
                let (width, height) = p.layer_source_size(&l).filter(|&(x, y)| x > 0 && y > 0).ok_or(R::ParentAnchor)?;
                [f64::from(width), f64::from(height)]
            }
            LayerType::Text | LayerType::Shape => [1., 1.],
            _ => return Err(R::ParentAnchor),
        };
        let anchor = if info.layer_type == LayerType::Av { t.anchor_px(units[0], units[1]) } else { t.text_anchor_px() };
        let clock = h.time_base.timescale;
        let delay = super::timing::ticks(info.start, clock)?;
        let mut extra = super::sampled::Extra::read(l, &t, units, clock, delay)?;
        let mut scan = super::super::literal::parent(l, h, true)?;
        super::super::controllers::apply(p, l, h, &mut scan, super::super::controllers::Scope::Parent);
        let layers::Axes { width, mut widths, mut keys } = layers::axes(l, &t, true)?;
        let mut pos = layers::linear_keys(l, t.position.source, "ADBE Position", |v| Some([*v.first()?, *v.get(1)?])).ok_or(R::TransformPosition)?;
        let channels = if scan.position.is_empty() { layers::position_count(l, clock, &mut pos) } else { usize::from(!pos.is_empty()) };
        let accounted = usize::from(!keys.is_empty()) + channels + extra.animated();
        if scan.animated < accounted {
            return Err(R::ParentChannels);
        }
        if scan.animated > 0 && (info.stretch_den == 0 || u32::try_from(info.stretch).ok() != Some(info.stretch_den)) {
            return Err(R::Timing);
        }

        super::timing::shift(l, clock, delay, &mut [&mut widths, &mut keys], &mut pos)?;
        let layers::Axes { width, widths, keys } = layers::expression_axes(&scan, layers::Axes { width, widths, keys });
        let rotation = expression_angles(&scan, &mut extra, t.rotation_degrees.value, h)?;
        let mut origin = t.position.value;
        if let Some(k) = pos.first() {
            origin = [k.1[0], k.1[1], 0.];
        }
        if let Some(first) = scan.position.first() {
            origin = [first.1[0], first.1[1], 0.];
            pos.clone_from(&scan.position);
        }
        for layer in output.iter_mut() {
            layer.literal.inherit(&scan, scan.animated > accounted, info.is_auto_oriented(), false);
            let m = super::sampled::Motion {
                anchor,
                anchors: &extra.anchors,
                origin,
                positions: &pos,
                scale: keys.first().map_or(t.scale_percent.value[1], |k| k.1),
                scales: &keys,
                width,
                widths: &widths,
                rotation,
                rotations: &extra.angles,
                opacity: 100.,
                fades: &[],
            };
            if let Some(space) = layer.literal.spaces.first_mut()
                && super::spatial::parent_motion(space, &m, h.time_base, duration).is_none()
            {
                super::spatial::fallback(layer);
            }
            if m.needs_samples(layer) {
                m.apply(layer, h.time_base, duration)?;
                continue;
            }
            project(layer, anchor, origin, keys.first().map_or(t.scale_percent.value[1], |k| k.1), &keys).ok_or(R::ParentProjection)?;
            if rotation != 0. {
                rotate(layer, origin, rotation).ok_or(R::ParentRotation)?;
            }
            translate(layer, origin, &pos).ok_or(R::ParentTranslation)?;
        }
        let Some(next) = info.parent_id else { return Ok(()) };
        id = next;
    }
}

pub(super) fn rotate(layer: &mut Layer, origin: [f64; 3], degrees: f64) -> Option<()> {
    let (sin, cos) = degrees.to_radians().sin_cos();
    for point in std::iter::once(&mut layer.position).chain(layer.positions.iter_mut().map(|k| &mut k.1)) {
        let (x, y) = (point[0] - origin[0], point[1] - origin[1]);
        *point = [origin[0] + x * cos - y * sin, origin[1] + x * sin + y * cos];
        if !point.iter().all(|v| v.abs() <= 100_000.) {
            return None;
        }
    }
    for angle in std::iter::once(&mut layer.rotation).chain(layer.rotations.iter_mut().map(|k| &mut k.1)) {
        *angle += degrees;
        if angle.abs() > 100_000. {
            return None;
        }
    }
    // A published local rotation cannot directly replace a projected angle.
    layer.literal.rotation = Some(layer.rotation);
    Some(())
}
