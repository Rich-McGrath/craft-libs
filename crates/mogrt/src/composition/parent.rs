//! Same-composition 2D parenting, limited to partial text recovery.
//! A parent's image, eye switch, opacity and effects do not composite
//! with the child. Only the parent's spatial transform is inherited.
use super::{Layer, R, layers, project, translate};
use craft_aep::{Comp, CompHeader, LayerType, Project, ValueSource};
use std::collections::{HashMap, HashSet};

pub(super) fn apply<'f, 'a>(
    p: &Project<'f, 'a>,
    comp: &Comp<'f, 'a>,
    h: &CompHeader,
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
        if info.is_auto_oriented() {
            return Err(R::ParentTransform);
        }
        let t = l.transform(h.width.into(), h.height.into()).ok_or(R::ParentTransform)?;
        if !matches!(t.anchor_fraction.source, ValueSource::Stored | ValueSource::Default) {
            return Err(R::ParentAnchor);
        }
        if !matches!(t.rotation_degrees.source, ValueSource::Stored | ValueSource::Default)
            || t.rotation_degrees.value.abs() > 100_000.
            || !t.rotation_degrees.value.is_finite()
            || t.scale_percent.source == ValueSource::Unreadable
            || t.position.source == ValueSource::Unreadable
            || t.scale_percent.value[0] != t.scale_percent.value[1]
        {
            return Err(R::ParentTransform);
        }
        let anchor = match info.layer_type {
            LayerType::Av if t.anchor_fraction.value[..2] == [0., 0.] => [0.; 3],
            LayerType::Av => {
                let (w, height) = p.layer_source_size(&l).filter(|&(x, y)| x > 0 && y > 0).ok_or(R::ParentAnchor)?;
                t.anchor_px(w.into(), height.into())
            }
            LayerType::Text => t.text_anchor_px(),
            LayerType::Shape if t.anchor_fraction.source == ValueSource::Default => [0.; 3],
            _ => return Err(R::ParentAnchor),
        };
        let scan = super::super::literal::parent(l, h).ok_or(R::ParentExpression)?;
        let mut keys = layers::scale_keys(l, t.scale_percent.source).ok_or(R::Animation)?;
        let mut pos = layers::linear_keys(l, t.position.source, "ADBE Position", |v| Some([*v.first()?, *v.get(1)?])).ok_or(R::Animation)?;
        if scan.animated != usize::from(!keys.is_empty()) + usize::from(!pos.is_empty()) {
            return Err(R::ParentTransform);
        }
        if scan.animated > 0 && (info.stretch_den == 0 || u32::try_from(info.stretch).ok() != Some(info.stretch_den)) {
            return Err(R::Timing);
        }
        let clock = h.time_base.timescale;
        super::timing::shift(l, clock, super::timing::ticks(info.start, clock)?, &mut [&mut keys], &mut pos)?;
        let mut origin = t.position.value;
        if let Some(k) = pos.first() {
            origin = [k.1[0], k.1[1], 0.];
        }
        if let Some(first) = scan.position.first() {
            origin = [first.1[0], first.1[1], 0.];
            pos = scan.position;
        }
        for layer in output.iter_mut() {
            layer.literal.skipped_parent_expression |= scan.skipped_parent_expression;
            project(layer, anchor, origin, keys.first().map_or(t.scale_percent.value[0], |k| k.1), &keys).ok_or(R::ParentTransform)?;
            if t.rotation_degrees.value != 0. {
                rotate(layer, origin, t.rotation_degrees.value).ok_or(R::ParentTransform)?;
            }
            translate(layer, origin, &pos).ok_or(R::ParentTransform)?;
        }
        let Some(next) = info.parent_id else { return Ok(()) };
        id = next;
    }
}

fn rotate(layer: &mut Layer, origin: [f64; 3], degrees: f64) -> Option<()> {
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
