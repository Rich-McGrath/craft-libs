//! Reuse the same transform and trim path as the title. Only add visible
//! rectangles in an ancestor or direct sibling stack of recovered text.
use super::{Channel, Target, graph};
use crate::composition::{Content, Layer};
use craft_aep::{LayerType, Project, Rational};
use std::collections::HashSet;

fn behind(order: &[usize], back: &[usize]) -> bool {
    !back.is_empty() && order > back && !order.starts_with(back)
}

fn report(out: &mut [(Vec<usize>, Layer)], tag: &'static str) {
    if let Some((_, first)) = out.first_mut() {
        first.literal.fx_channels.insert(tag);
    }
}

pub(super) fn append<'f, 'a>(p: &Project<'f, 'a>, comps: &graph::Index<'f, 'a>, root: u32, duration: Rational, out: &mut Vec<(Vec<usize>, Layer)>) {
    let mut prefixes = HashSet::new();
    let Some(back) = out.iter().map(|(order, _)| order).max().cloned() else {
        return;
    };
    for (order, _) in out.iter() {
        for i in 0..order.len() {
            prefixes.insert(order[..i].to_vec());
        }
    }
    let mut ids = comps.keys().copied().collect::<Vec<_>>();
    ids.sort_unstable();
    let mut budget = 64usize;
    for cid in ids {
        let comp = &comps[&cid];
        let mut mattes = HashSet::new();
        let mut previous = None;
        let mut shapes = Vec::new();
        let solo = comp.layers().take(128).any(|l| l.header().is_some_and(|h| h.is_solo()));
        for l in comp.layers().take(128) {
            let Some(h) = l.header() else { return };
            if let Some(m) = l.track_matte() {
                mattes.extend(m.layer.or(previous));
            }
            previous = Some(h.id);
            if !h.is_enabled() || h.is_guide() || h.is_null_object() {
                continue;
            }
            if h.layer_type == LayerType::Shape && l.effects().is_empty() {
                shapes.push((h.id, false));
            } else if h.layer_type == LayerType::Av
                && !h.is_adjustment()
                && (!solo || h.is_solo())
                && h.source_id.is_some_and(|id| !comps.contains_key(&id))
                && p.layer_source(&l).and_then(|i| i.footage()).is_some_and(|f| f.is_solid)
            {
                if h.is_effects_enabled() {
                    for fx in l.effects().iter().filter(|fx| fx.enabled() == Some(true)).take(64) {
                        let tag = match fx.match_name() {
                            "ADBE Fill" | "ADBE Tint" => "solid_color",
                            "ADBE Ramp" | "ADBE 4ColorGradient" => "solid_gradient",
                            "ADBE Fractal Noise" | "ADBE Turbulent Noise" => "solid_noise",
                            "ADBE Glo2" | "ADBE Glow" => "solid_glow",
                            "ADBE Geometry2" | "ADBE Transform" => "solid_geometry",
                            _ => "solid_other_effect",
                        };
                        report(out, tag);
                    }
                }
                shapes.push((h.id, true));
            }
        }
        for (id, solid) in shapes.into_iter().filter(|(k, _)| !mattes.contains(k)) {
            if budget == 0 || out.len() >= 64 {
                return;
            }
            budget -= 1;
            let target = Target { composition: cid, layer: id, channel: Channel::LayerOpacity };
            let Ok(routes) = graph::routes(comps, root, &target) else { continue };
            for (path, order) in routes {
                if budget == 0 || out.len() >= 64 {
                    return;
                }
                if order.is_empty() || !prefixes.contains(&order[..order.len() - 1]) {
                    continue;
                }
                if solid && !behind(&order, &back) {
                    report(out, "solid_foreground");
                    continue;
                }
                budget -= 1;
                let scope = graph::Scope { duration, path: Some(&path), dependent: false };
                let mut layers = match graph::flatten(p, comps, root, scope) {
                    Ok(v) => v,
                    Err(e) => {
                        if solid {
                            report(
                                out,
                                match e {
                                    crate::composition::Reason::Effect => "solid_effect",
                                    crate::composition::Reason::Mask | crate::composition::Reason::Matte => "solid_mask",
                                    crate::composition::Reason::LayerBlend => "solid_blend",
                                    crate::composition::Reason::Layer3D => "solid_3d",
                                    crate::composition::Reason::Source => "solid_source",
                                    _ => "solid_transform",
                                },
                            );
                        }
                        continue;
                    }
                };
                if layers.len() != 1 {
                    continue;
                }
                let Some(l) = layers.pop() else { continue };
                if solid && (l.literal.skipped_effects || !l.masks.is_empty() || !l.matte_omissions().is_empty()) {
                    report(out, "solid_composite");
                } else if matches!(l.content, Content::Rectangle { .. })
                    && !l.omitted_matte()
                    && !l.omitted_animation()
                    && !l.omitted_parent_expression()
                {
                    if solid {
                        report(out, "solid_background");
                    }
                    out.push((order, l));
                } else if solid {
                    report(out, "solid_incomplete");
                }
            }
        }
    }
}

#[test]
fn only_solid_routes_behind_the_rearmost_text_are_eligible() {
    assert!(behind(&[2], &[1, 3]));
    assert!(behind(&[1, 4], &[1, 3]));
    assert!(!behind(&[1, 2], &[1, 3]));
    assert!(!behind(&[1, 3, 1], &[1, 3]));
    assert!(!behind(&[1], &[1, 3]));
    assert!(!behind(&[2], &[]));
}
