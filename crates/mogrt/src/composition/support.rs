//! Reuse the same transform and trim path as the title. Only add visible
//! rectangles in an ancestor or direct sibling stack of recovered text.
use super::{Channel, Target, graph};
use crate::composition::{Content, Layer};
use craft_aep::{LayerType, Project, Rational};
use std::collections::HashSet;

pub(super) fn append(p: &Project<'_, '_>, comps: &graph::Index<'_, '_>, root: u32, duration: Rational, out: &mut Vec<(Vec<usize>, Layer)>) {
    let mut prefixes = HashSet::new();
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
        for l in comp.layers().take(128) {
            let Some(h) = l.header() else { return };
            if let Some(m) = l.track_matte() {
                mattes.extend(m.layer.or(previous));
            }
            previous = Some(h.id);
            if h.layer_type == LayerType::Shape && h.is_enabled() && !h.is_guide() && !h.is_null_object() && l.effects().is_empty() {
                shapes.push(h.id);
            }
        }
        for id in shapes.into_iter().filter(|k| !mattes.contains(k)) {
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
                budget -= 1;
                let scope = graph::Scope { duration, path: Some(&path), dependent: false };
                let Ok(mut layers) = graph::flatten(p, comps, root, scope) else { continue };
                if layers.len() != 1 {
                    continue;
                }
                let Some(l) = layers.pop() else { continue };
                if matches!(l.content, Content::Rectangle { .. }) && !l.omitted_matte() && !l.omitted_animation() && !l.omitted_parent_expression() {
                    out.push((order, l));
                }
            }
        }
    }
}
