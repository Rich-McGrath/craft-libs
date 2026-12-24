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
            if [t.scale_percent.source, t.position.source, t.opacity_percent.source, t.rotation_degrees.source, t.anchor_fraction.source]
                .iter()
                .any(|v| !matches!(v, ValueSource::Stored | ValueSource::Default))
                || t.rotation_degrees.value != 0.
                || t.scale_percent.value[0] != t.scale_percent.value[1]
                || t.opacity_percent.value != 100.
            {
                return None;
            }
            let scale = t.scale_percent.value[0] / 100.;
            if !(0.001..=10.).contains(&scale) {
                return None;
            }
            let a = t.anchor_px(nh.width.into(), nh.height.into());
            let project = |pos: &mut [f64; 2]| {
                for (i, x) in pos.iter_mut().enumerate() {
                    *x = (*x - a[i]) * scale + t.position.value[i];
                    if !x.is_finite() || x.abs() > 100_000. {
                        return None;
                    }
                }
                Some(())
            };
            for mut l in visit(p, comps, child, seen, depth + 1)? {
                project(&mut l.position)?;
                for (_, pt) in &mut l.positions {
                    project(pt)?
                }
                l.scale *= scale;
                for (_, v) in &mut l.keys {
                    *v *= scale
                }
                if l.scale > 1000. || l.keys.iter().any(|(_, v)| *v > 1000.) {
                    return None;
                }
                out.push(l);
            }
        }
        if out.len() > 64 {
            return None;
        }
    }
    Some(out)
}
