//! Resolve a unique root and flatten same-clock, full-length precompositions.
//! A property is identified by both its composition and its layer.
use super::{Layer, layers};
use crate::{Project, Template};
use craft_aep::{BlendMode, Comp, LayerType, ValueSource};
use std::collections::{HashMap, HashSet};

type Index<'f, 'a> = HashMap<u32, Comp<'f, 'a>>;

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

pub(super) fn flatten(p: &craft_aep::Project<'_, '_>, comps: &Index<'_, '_>, root: u32) -> Option<Vec<Layer>> {
    let mut seen = HashSet::new();
    visit(p, comps, root, &mut seen, 0)
}

fn visit(p: &craft_aep::Project<'_, '_>, comps: &Index<'_, '_>, id: u32, seen: &mut HashSet<u32>, depth: usize) -> Option<Vec<Layer>> {
    // Reject repeated instances too: one author binding must not silently
    // edit just one copy of a shared composition.
    if depth > 8 || !seen.insert(id) {
        return None;
    }
    let comp = comps.get(&id)?;
    let h = comp.header()?;
    let duration = comp.duration_ratio()?;
    let mut out = vec![];
    let mut ids = HashSet::new();
    for layer in comp.layers() {
        let info = layer.header()?;
        if !ids.insert(info.id) || ids.len() > 128 {
            return None;
        }
        if !info.is_enabled() || info.is_guide() {
            continue;
        }
        if info.layer_type != LayerType::Av {
            let mut value = layers::convert(p, layer, &h, duration)?;
            value.composition = id;
            out.push(value);
        } else {
            let child = info.source_id?;
            let nested = comps.get(&child)?;
            let nh = nested.header()?;
            if nh.time_base.timescale != h.time_base.timescale
                || nested.duration_ratio()?.reduced() != duration.reduced()
                || nh.pixel_aspect.num != nh.pixel_aspect.den
                || info.start.num != 0
                || info.in_relative.num != 0
                || info.out_relative.reduced() != duration.reduced()
                || info.stretch_den == 0
                || u32::try_from(info.stretch).ok()? != info.stretch_den
                || info.parent_id.is_some()
                || info.is_three_d()
                || info.is_adjustment()
                || info.is_null_object()
                || info.blend_mode != BlendMode::Normal
                || !layer.effects().is_empty()
                || layer.track_matte().is_some()
                || !layer.mask_atoms().is_empty()
            {
                return None;
            }
            let t = layer.transform(h.width.into(), h.height.into())?;
            if [t.position.source, t.opacity_percent.source, t.rotation_degrees.source, t.anchor_fraction.source]
                .iter()
                .any(|v| !matches!(v, ValueSource::Stored | ValueSource::Default))
                || t.scale_percent.source == ValueSource::Unreadable
                || t.rotation_degrees.value != 0.
                || t.scale_percent.value[0] != t.scale_percent.value[1]
                || t.opacity_percent.value != 100.
            {
                return None;
            }
            let keys = layers::scale_keys(layer, t.scale_percent.source)?;
            if super::literal::inspect(layer, false)?.animated != usize::from(!keys.is_empty()) {
                return None;
            }
            let a = t.anchor_px(nh.width.into(), nh.height.into());
            for mut l in visit(p, comps, child, seen, depth + 1)? {
                project(&mut l, a, t.position.value, t.scale_percent.value[0], &keys)?;
                out.push(l);
            }
        }
        if out.len() > 64 {
            return None;
        }
    }
    Some(out)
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
    if keys.is_empty() {
        if !(0.1..=1000.).contains(&percent) {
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
        if !l.keys.is_empty() || !l.positions.is_empty() {
            return None;
        }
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

    fn child() -> Layer {
        Layer {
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
