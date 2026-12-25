//! Reuse the same transform and trim path as the title. Only add visible
//! rectangles in the text stack or a verified full-canvas background.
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

// A partial text projection already retains the stored parent transform.
// Keep the same motion on its backdrop when only the spatial formula is
// missing. Never turn missing opacity, timing, masks or effects into an
// unbounded opaque layer.
fn stored_spatial_only(tags: &[&str]) -> bool {
    let projected = tags.contains(&"solid_parent_opacity_projected") && !tags.contains(&"solid_parent_opacity_unresolved");
    (projected || tags.iter().any(|&s| matches!(s, "position" | "scale" | "rotation" | "anchor")))
        && (projected || !tags.contains(&"opacity"))
        && !tags.iter().any(|&s| matches!(s, "timing" | "effect" | "orientation" | "unknown"))
}

// Expand beyond the text ancestors only through full-canvas, identity
// precomps. Their canvas clip is equivalent to the final canvas clip.
// Exclude matte sources and soloed-out siblings even if enabled.
fn full_canvas(comps: &graph::Index<'_, '_>, root: u32, path: &[u32]) -> Option<()> {
    use craft_aep::ValueSource::{Default, Stored};
    let mut comp = comps.get(&root)?;
    for step in path.iter().take(path.len().checked_sub(1)?) {
        let h = comp.header()?;
        let mut prev = None;
        let mut solo = false;
        let mut found = None;
        for layer in comp.layers().take(128) {
            let info = layer.header()?;
            if layer.track_matte().is_some_and(|m| m.layer.or(prev) == Some(*step)) {
                return None;
            }
            prev = Some(info.id);
            solo |= info.is_solo();
            if info.id == *step {
                found = Some(layer);
            }
        }
        let layer = found?;
        let info = layer.header()?;
        if (solo && !info.is_solo())
            || info.parent_id.is_some()
            || layer.track_matte().is_some()
            || !layer.mask_atoms().is_empty()
            || !layer.effects().is_empty()
        {
            return None;
        }
        let scan = crate::composition::literal::parent(layer, &h, false).ok()?;
        if !scan.omitted_channels().is_empty() || !scan.projected_channels().is_empty() || scan.animated != 0 {
            return None;
        }
        let tr = layer.transform(h.width.into(), h.height.into())?;
        if [tr.position.source, tr.anchor_fraction.source, tr.scale_percent.source, tr.rotation_degrees.source, tr.opacity_percent.source]
            .iter()
            .any(|s| !matches!(s, Default | Stored))
            || tr.position.value != tr.anchor_px(h.width.into(), h.height.into())
            || tr.scale_percent.value[..2] != [100., 100.]
            || tr.rotation_degrees.value != 0.
            || tr.opacity_percent.value != 100.
        {
            return None;
        }
        comp = comps.get(&info.source_id?)?;
        let nh = comp.header()?;
        if (nh.width, nh.height) != (h.width, h.height) {
            return None;
        }
    }
    Some(())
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
            if h.layer_type == LayerType::Shape && (!solo || h.is_solo()) && !h.is_adjustment() && l.effects().is_empty() {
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
                            "ADBE Color Control" | "ADBE Slider Control" | "ADBE Checkbox Control" | "ADBE Point Control" | "ADBE Angle Control" => {
                                "solid_controller"
                            }
                            "ADBE Gaussian Blur 2" | "ADBE Box Blur2" | "ADBE Fast Blur" | "ADBE Directional Blur" => "solid_blur",
                            "ADBE Venetian Blinds" | "ADBE Linear Wipe" | "ADBE Radial Wipe" => "solid_wipe",
                            "ADBE Set Matte2" | "ADBE Set Matte" | "ADBE Linear Color Key" => "solid_matte_effect",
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
                if order.is_empty() {
                    continue;
                }
                let nested = !prefixes.contains(&order[..order.len() - 1]);
                if !solid {
                    report(out, if nested { "vector_nested" } else { "vector_local" });
                    report(out, if behind(&order, &back) { "vector_rear" } else { "vector_front" });
                    if let Some(source) = comp.layers().take(128).find(|l| l.header().is_some_and(|h| h.id == id)) {
                        if let Some(craft_aep::PropNode::Group(g)) = source.properties().and_then(|p| {
                            p.find(&["ADBE Root Vectors Group", "ADBE Vector Group", "ADBE Vectors Group", "ADBE Vector Graphic - Stroke"])
                        }) {
                            report(
                                out,
                                match g.get("ADBE Vector Stroke Color") {
                                    Some(craft_aep::PropNode::Property(c)) if c.expression_enabled() == Some(true) => "vector_stroke_formula",
                                    Some(craft_aep::PropNode::Property(c)) if c.is_animated() => "vector_stroke_animated",
                                    Some(_) => "vector_stroke_record",
                                    None => "vector_stroke_no_record",
                                },
                            );
                            if let Some(craft_aep::PropNode::Property(w)) = g.get("ADBE Vector Stroke Width") {
                                if w.expression_enabled() == Some(true) {
                                    report(out, "vector_stroke_width_formula");
                                }
                                if w.is_animated() {
                                    report(out, "vector_stroke_width_keys");
                                }
                            }
                        }
                        for group in source.shape_groups().iter().take(16) {
                            let mut paint = false;
                            for item in group.items.iter().take(32) {
                                match item {
                                    craft_aep::ShapeItem::Stroke { stroke, .. } => {
                                        if stroke.width.is_some() {
                                            report(out, "vector_stroke_width");
                                        }
                                        if stroke.color.is_some() {
                                            report(out, "vector_stroke_color");
                                        }
                                    }
                                    craft_aep::ShapeItem::Fill { color: Some(_), .. } => paint = true,
                                    craft_aep::ShapeItem::Path { paths, .. } if paths.iter().any(|p| p.open) => report(out, "vector_unclosed"),
                                    _ => (),
                                }
                            }
                            if !paint {
                                if group.items.iter().any(|i| matches!(i, craft_aep::ShapeItem::Stroke { .. })) {
                                    report(out, "vector_outline_only");
                                }
                                if let Some(index) = group.items.iter().position(|i| matches!(i, craft_aep::ShapeItem::GradientFill { .. })) {
                                    report(out, "vector_gradient_only");
                                    if let Some(h) = comp.header() {
                                        let mut tags = std::collections::BTreeSet::new();
                                        if let Err(reason) = crate::composition::layers::vector_gradient::read(p, source, &h, group, index, &mut tags)
                                        {
                                            report(out, reason);
                                        }
                                        for tag in tags {
                                            report(out, tag);
                                        }
                                    }
                                }
                                report(out, "vector_no_fill");
                            }
                        }
                        let mut tags = vec![];
                        crate::composition::matte::shape_features(source, &mut tags);
                        for tag in tags {
                            match tag {
                                "rectangle" => report(out, "vector_rectangle"),
                                "path" => report(out, "vector_path"),
                                "gradient" => report(out, "vector_gradient"),
                                "stroke" => report(out, "vector_stroke"),
                                "animated_path" => report(out, "vector_animated"),
                                "fill" => report(out, "vector_fill"),
                                _ => {}
                            }
                        }
                    }
                }
                if nested && (!solid || full_canvas(comps, root, &path).is_none()) {
                    if solid {
                        report(out, "solid_nested_clip");
                        report(out, if behind(&order, &back) { "solid_nested_rear" } else { "solid_nested_front" });
                        if let Some(source) = comp.layers().take(128).find(|l| l.header().is_some_and(|h| h.id == id)) {
                            if !source.mask_atoms().is_empty() {
                                report(out, "solid_nested_masks");
                            }
                            if source.track_matte().is_some() {
                                report(out, "solid_nested_matte");
                            }
                            for fx in source.effects().iter().filter(|f| f.enabled() == Some(true)).take(32) {
                                report(
                                    out,
                                    match fx.match_name() {
                                        "ADBE Fill" | "ADBE Tint" => "solid_nested_fill",
                                        "ADBE Ramp" => "solid_nested_ramp",
                                        "ADBE Gaussian Blur 2" | "ADBE Fast Blur" | "ADBE Box Blur2" => "solid_nested_blur",
                                        _ => "solid_nested_other",
                                    },
                                );
                            }
                        }
                    }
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
                        if !solid {
                            use crate::composition::Reason as R;
                            report(
                                out,
                                match e {
                                    R::Shape => "vector_items",
                                    R::LayerLimit => "vector_groups",
                                    R::Transform => "vector_transform",
                                    R::Expression => "vector_expression_lost",
                                    R::Source => "vector_paint",
                                    R::Graph => "vector_record",
                                    R::Animation => "vector_keys",
                                    R::Mask => "vector_open",
                                    R::LayerBlend => "vector_blend",
                                    _ => "vector_unsupported",
                                },
                            );
                        }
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
                let Some(mut l) = layers.pop() else { continue };
                let gradient = l.literal.ramp.is_some() || l.literal.radial.is_some();
                let stored_parent = solid && l.omitted_parent_expression() && stored_spatial_only(&l.omitted_channels());
                if solid {
                    let ramp = gradient || l.literal.fx_channels.iter().any(|s| s.starts_with("solid_ramp_"));
                    if ramp {
                        for &tag in l.matte_omissions() {
                            report(out, tag);
                        }
                        for tag in l.omitted_channels() {
                            match tag {
                                "opacity" => report(out, "solid_ramp_opacity"),
                                "timing" => report(out, "solid_ramp_timing"),
                                "position" | "scale" | "rotation" | "anchor" => report(out, "solid_ramp_spatial"),
                                "unknown" => report(out, "solid_ramp_unknown"),
                                _ => (),
                            }
                        }
                        for (test, tag) in [
                            (l.omitted_matte(), "solid_ramp_matte_lost"),
                            (!l.matte_omissions().is_empty() && !l.omitted_matte(), "solid_ramp_partial_mask"),
                            (l.omitted_parent_expression(), "solid_ramp_parent"),
                            (gradient && l.omitted_animation(), "solid_ramp_animation"),
                        ] {
                            if test {
                                report(out, tag);
                            }
                        }
                    }
                    for &tag in &l.literal.fx_channels {
                        if tag.starts_with("solid_") || tag.starts_with("color_") || tag.starts_with("fill_") || tag.starts_with("tint_") {
                            report(out, tag);
                        }
                    }
                    for (test, tag) in [
                        (l.literal.skipped_effects, "solid_unresolved_effect"),
                        (l.omitted_matte(), "solid_matte_lost"),
                        (!l.matte_omissions().is_empty() && !l.omitted_matte(), "solid_matte_partial"),
                        (l.omitted_animation(), "solid_omitted_channels"),
                        (l.omitted_parent_expression(), "solid_parent_formula"),
                    ] {
                        if test {
                            report(out, tag);
                        }
                    }
                }
                // The authored closed path is usable as a partial mask. Keep
                // its stroke/gradient and expression omissions on the layer.
                let path_backdrop = solid
                    && gradient
                    && !l.masks.is_empty()
                    && l.matte_omissions().contains(&"matte_bezier_path")
                    && !l.literal.fx_channels.contains("solid_parent_opacity_unresolved")
                    && !l.omitted_channels().contains(&"timing");
                let vector =
                    !solid && l.literal.fx_channels.contains("vector_plate") && !l.masks.is_empty() && !l.omitted_channels().contains(&"timing");
                if l.literal.vector_gradient.is_some()
                    && (!vector || l.omitted_matte() || l.literal.fx_channels.contains("solid_parent_opacity_unresolved"))
                {
                    report(out, "gradient_unresolved_coverage");
                    if !l.literal.fx_channels.contains("vector_native_stroke") {
                        continue;
                    }
                    l.literal.vector_gradient = None;
                    l.literal.fx_channels.insert("vector_gradient_omitted");
                }
                if vector && !behind(&order, &back) && l.literal.fx_channels.contains("solid_parent_opacity_unresolved") {
                    report(out, "vector_ancestor_opacity");
                    for &tag in &l.literal.fx_channels {
                        if tag.starts_with("group_") || tag.starts_with("vector_") && tag != "vector_plate" && tag != "vector_native_stroke" {
                            report(out, tag);
                        }
                    }
                    continue;
                }
                if vector && !behind(&order, &back) {
                    report(out, "vector_foreground");
                }
                if !solid && l.literal.fx_channels.contains("vector_plate") && !vector {
                    report(out, "vector_partial_omission");
                    if l.literal.fx_channels.contains("solid_parent_opacity_unresolved") {
                        report(out, "vector_ancestor_opacity");
                    }
                    if l.omitted_channels().contains(&"timing") {
                        report(out, "vector_timing");
                    }
                }
                if !solid && l.omitted_matte() {
                    report(out, "vector_matte_lost");
                }
                if solid && (l.literal.skipped_effects || (!path_backdrop && !l.matte_omissions().is_empty())) {
                    report(out, "solid_composite");
                } else if matches!(l.content, Content::Rectangle { .. })
                    && !l.omitted_matte()
                    && (path_backdrop || vector || (!l.omitted_animation() && (!l.omitted_parent_expression() || stored_parent)))
                {
                    if solid {
                        if path_backdrop {
                            report(out, "solid_ramp_path_approximate");
                        }
                        if stored_parent {
                            report(out, "solid_stored_parent");
                        }
                        if !l.masks.is_empty() {
                            report(out, "solid_masked_background");
                        }
                        if nested {
                            report(out, "solid_nested_background");
                        }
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
fn stored_solid_parent_requires_only_spatial_omissions() {
    assert!(stored_spatial_only(&["position", "expr_layer", "scale"]));
    assert!(stored_spatial_only(&["opacity", "solid_parent_opacity_projected"]));
    assert!(!stored_spatial_only(&["opacity", "solid_parent_opacity_projected", "solid_parent_opacity_unresolved"]));
    assert!(!stored_spatial_only(&[]));
    for missing in ["effect", "opacity", "timing", "unknown", "orientation"] {
        assert!(!stored_spatial_only(&["position", missing]));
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

#[test]
fn nested_solid_gate_rejects_animated_canvas_clips() -> Result<(), crate::composition::Reason> {
    use crate::composition::Reason;
    let Some(dir) = craft_testkit::corpus::pinned(Some("CRAFT_MOGRT_NATIVE"), include_str!("../../tests/it/native.tsv")) else {
        return Ok(());
    };
    let data = std::fs::read(dir.join("Export4/Native27.mogrt")).map_err(|_| Reason::Graph)?;
    let report = crate::read(data.into(), &crate::Options::default()).map_err(|_| Reason::Graph)?;
    let Some(crate::Project::Aep { bytes, .. }) = &report.template.project else { return Err(Reason::Graph) };
    let file = craft_aep::parse(bytes).map_err(|_| Reason::Graph)?;
    let p = Project::new(&file).ok_or(Reason::Graph)?;
    let (root, comps) = graph::index(&p, &report.template).ok_or(Reason::Graph)?;
    let owner = comps.get(&root).ok_or(Reason::Graph)?.layers().find(|l| p.layer_source(l).and_then(|s| s.comp()).is_some()).ok_or(Reason::Graph)?;
    let h = owner.header().ok_or(Reason::Graph)?;
    let child = comps.get(&h.source_id.ok_or(Reason::Graph)?).ok_or(Reason::Graph)?.layers().next().and_then(|l| l.header()).ok_or(Reason::Graph)?;
    // The root precomp scales from 100 to 50 percent over the work area.
    assert!(full_canvas(&comps, root, &[h.id]).is_some());
    assert!(full_canvas(&comps, root, &[h.id, child.id]).is_none());
    Ok(())
}
