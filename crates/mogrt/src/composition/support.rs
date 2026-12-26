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

// Classify the receiver in local coordinates, before any parent motion.
// A small square bounding box alone does not establish a square path.
fn local_extent([w, h]: [f64; 2], short_side: f64) -> &'static str {
    let large = w.max(h);
    if !(w > 0. && h > 0. && short_side > 0.) {
        "lost_matte_extent_unknown"
    } else if large <= short_side / 8. {
        if w.min(h) >= large * 0.95 { "lost_matte_small_square_bounds" } else { "lost_matte_small_bounds" }
    } else if large <= short_side {
        "lost_matte_medium_bounds"
    } else {
        "lost_matte_large_bounds"
    }
}

fn report_vector_loss(l: &Layer, out: &mut [(Vec<usize>, Layer)], short_side: f64) {
    for &reason in l.matte_omissions().iter().rev().take(48) {
        report(out, reason);
    }
    let rect = l.literal.fx_channels.contains("vector_rect_preview");
    report(out, if rect { "lost_matte_rectangle" } else { "lost_matte_path" });
    if let Content::Rectangle { size, fill, stroke, width } = &l.content {
        let filled = fill[3] > 0. || l.literal.vector_gradient.is_some();
        report(
            out,
            match (filled, *width > 0. && stroke[3] > 0.) {
                (true, true) => "lost_matte_fill_stroke",
                (true, false) => "lost_matte_fill",
                (false, true) => "lost_matte_stroke",
                _ => "lost_matte_no_paint",
            },
        );
        let extent = local_extent(*size, short_side);
        report(out, extent);
        if rect && filled && extent == "lost_matte_small_square_bounds" {
            report(out, "lost_matte_small_filled_square");
        }
    }
    for (present, tag) in [
        (l.literal.vector_gradient.is_some(), "lost_matte_gradient"),
        (!l.opacities.is_empty(), "lost_matte_opacity_keys"),
        (l.opacity <= 0., "lost_matte_zero_opacity"),
        (!l.keys.is_empty() || !l.horizontal_keys().is_empty(), "lost_matte_scale_keys"),
        (!l.positions.is_empty(), "lost_matte_position_keys"),
        (l.masks.first().is_some_and(|m| m.keys.len() > 1), "lost_matte_geometry_keys"),
    ] {
        if present {
            report(out, tag);
        }
    }
}

#[test]
fn local_extent_categories_are_relative_to_the_short_canvas_axis() {
    assert_eq!(local_extent([32., 33.], 1080.), "lost_matte_small_square_bounds");
    assert_eq!(local_extent([32., 64.], 1080.), "lost_matte_small_bounds");
    assert_eq!(local_extent([0., 0.], 1080.), "lost_matte_extent_unknown");
    assert_eq!(local_extent([160., 160.], 1080.), "lost_matte_medium_bounds");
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

// Expand beyond the text ancestors only through verified full-canvas
// precomps. Their canvas clip is equivalent to the final canvas clip.
// Exclude matte sources and soloed-out siblings even if enabled.
fn full_canvas<'f, 'a>(comps: &graph::Index<'f, 'a>, root: u32, path: &[u32], grid: Option<&Project<'f, 'a>>) -> Result<(), &'static str> {
    use craft_aep::ValueSource::{Default, Stored};
    let mut comp = comps.get(&root).ok_or("nested_record")?;
    'ancestor: for step in path.iter().take(path.len().checked_sub(1).ok_or("nested_record")?) {
        let h = comp.header().ok_or("nested_record")?;
        let mut prev = None;
        let mut solo = false;
        let mut found = None;
        for layer in comp.layers().take(128) {
            let info = layer.header().ok_or("nested_record")?;
            if layer.track_matte().is_some_and(|m| m.layer.or(prev) == Some(*step)) {
                return Err("nested_matte_source");
            }
            prev = Some(info.id);
            solo |= info.is_solo();
            if info.id == *step {
                found = Some(layer);
            }
        }
        let layer = found.ok_or("nested_record")?;
        let info = layer.header().ok_or("nested_record")?;
        if solo && !info.is_solo() {
            return Err("nested_solo");
        }
        if info.parent_id.is_some() && grid.is_none() {
            return Err("nested_parent");
        }
        if layer.track_matte().is_some() {
            return Err("nested_matte");
        }
        if !layer.mask_atoms().is_empty() && crate::composition::masks::read(layer, &h, 0).is_err() {
            return Err("nested_masks");
        }
        if !super::layers::controls_only(layer) {
            return Err("nested_effects");
        }
        let scan = crate::composition::literal::parent(layer, &h, false).map_err(|_| "nested_formula")?;
        if !scan.omitted_channels().is_empty() || !scan.projected_channels().is_empty() {
            return Err("nested_expression");
        }
        if scan.animated != 0 {
            return Err("nested_animation");
        }
        let tr = layer.transform(h.width.into(), h.height.into()).ok_or("nested_transform")?;
        if [tr.position.source, tr.anchor_fraction.source, tr.scale_percent.source, tr.rotation_degrees.source, tr.opacity_percent.source]
            .iter()
            .any(|s| !matches!(s, Default | Stored))
        {
            return Err("nested_transform");
        }
        if tr.rotation_degrees.value != 0. {
            return Err("nested_rotation");
        }
        if !(tr.opacity_percent.value > 0. && tr.opacity_percent.value <= 100.) {
            return Err("nested_opacity");
        }
        let enclosing = comp;
        comp = comps.get(&info.source_id.ok_or("nested_record")?).ok_or("nested_record")?;
        let nh = comp.header().ok_or("nested_record")?;
        let anchor = tr.anchor_px(nh.width.into(), nh.height.into());
        let mut point = tr.position.value;
        let mut scale = tr.scale_percent.value;
        if let Some(p) = grid {
            let mut next = info.parent_id;
            let mut seen = HashSet::from([info.id]);
            while let Some(id) = next {
                if !seen.insert(id) || seen.len() > 9 {
                    return Err("grid_parent_cycle");
                }
                let parent = enclosing.layers().take(128).find(|v| v.header().is_some_and(|h| h.id == id)).ok_or("grid_parent_missing")?;
                let head = parent.header().ok_or("grid_parent_header")?;
                next = head.parent_id;
                if head.is_three_d() || head.is_auto_oriented() || head.is_adjustment() {
                    return Err("grid_parent_unsupported");
                }
                let scan = crate::composition::literal::parent(parent, &h, true).map_err(|_| "grid_parent_formula")?;
                if !scan.omitted_channels().is_empty() || !scan.projected_channels().is_empty() {
                    return Err("grid_parent_expression");
                }
                // Keyed non-spatial controls do not move the parent canvas.
                // Validate each spatial property below.
                let t = parent.transform(h.width.into(), h.height.into()).ok_or("grid_parent_transform")?;
                // The grid is clipped to its solid. For a moving parent let
                // graph::parent apply the complete transform to that solid.
                // Only the grid preview can take this partial path.
                let axes = [t.position.source, t.anchor_fraction.source, t.scale_percent.source, t.rotation_degrees.source];
                if axes.contains(&craft_aep::ValueSource::Keyframed) && !axes.contains(&craft_aep::ValueSource::Unreadable) {
                    continue 'ancestor;
                }
                if axes.iter().any(|s| !matches!(s, Default | Stored)) || t.rotation_degrees.value != 0. {
                    return Err("grid_parent_transform");
                }
                let a = match head.layer_type {
                    LayerType::Av if t.anchor_fraction.value[..2] == [0., 0.] => t.anchor_px(1., 1.),
                    LayerType::Av => {
                        let (w, h) = p.layer_source_size(&parent).ok_or("grid_parent_source")?;
                        t.anchor_px(w.into(), h.into())
                    }
                    LayerType::Text | LayerType::Shape => t.text_anchor_px(),
                    _ => return Err("grid_parent_anchor"),
                };
                for i in 0..2 {
                    point[i] = t.position.value[i] + (point[i] - a[i]) * t.scale_percent.value[i] / 100.;
                    scale[i] *= t.scale_percent.value[i] / 100.;
                }
            }
        }
        for (axis, (canvas, source)) in [(h.width, nh.width), (h.height, nh.height)].into_iter().enumerate() {
            if !covers_axis(canvas.into(), source.into(), point[axis], anchor[axis], scale[axis]) {
                return Err("nested_crop");
            }
        }
    }
    Ok(())
}

// A translated or scaled child may overscan. Only flatten it when its
// full transformed canvas contains the visible parent in both axes.
fn covers_axis(canvas: f64, source: f64, position: f64, anchor: f64, scale: f64) -> bool {
    let start = position - anchor * scale / 100.;
    let end = start + source * scale / 100.;
    canvas > 0. && source > 0. && start.is_finite() && end.is_finite() && start.min(end) <= 0. && start.max(end) >= canvas
}

#[test]
fn nested_overscan_must_cover_both_edges() {
    assert!(covers_axis(1920., 1920., 960., 960., 100.));
    assert!(covers_axis(1920., 2200., 960., 1100., 100.));
    assert!(covers_axis(1920., 960., 960., 480., -200.));
    assert!(!covers_axis(1920., 1920., 959., 960., 100.));
    assert!(!covers_axis(1920., 1920., 960., 960., 50.));
    assert!(!covers_axis(1920., 1920., 960., f64::NAN, 100.));
}

fn report_shape_effects(l: craft_aep::Layer<'_, '_>, out: &mut [(Vec<usize>, Layer)]) {
    report(out, "vector_active_effects");
    for fx in l.effects().iter().filter(|fx| fx.enabled() != Some(false)).take(32) {
        report(
            out,
            match fx.match_name() {
                "ADBE Fill" | "ADBE Tint" => "vector_effect_fill",
                "ADBE Glow" | "ADBE Glo2" => "vector_effect_glow",
                "ADBE Ramp" => "vector_effect_ramp",
                "ADBE Gaussian Blur 2" | "ADBE Fast Blur" | "ADBE Box Blur2" => "vector_effect_blur",
                "ADBE Geometry2" | "ADBE Transform" => "vector_effect_transform",
                "ADBE Drop Shadow" => "vector_effect_shadow",
                "ADBE Color Control"
                | "ADBE Slider Control"
                | "ADBE Checkbox Control"
                | "ADBE Point Control"
                | "ADBE Angle Control"
                | "ADBE Layer Control" => "vector_effect_controller",
                "ADBE Set Matte" | "ADBE Set Matte2" | "ADBE Set Matte3" => "vector_effect_matte",
                "ADBE Linear Wipe" | "ADBE Radial Wipe" | "ADBE Venetian Blinds" => "vector_effect_wipe",
                "ADBE Motion Blur" | "ADBE Motion Blur 2" | "ADBE Directional Blur" => "vector_effect_motion",
                "ADBE Mirror" | "ADBE Tile" | "ADBE Motion Tile" => "vector_effect_repeat",
                "ADBE Stroke" | "ADBE Vegas" => "vector_effect_outline",
                _ => "vector_effect_other",
            },
        );
    }
    let mut features = vec![];
    crate::composition::matte::shape_features(l, &mut features);
    for (feature, tag) in [
        ("path", "vector_effect_path"),
        ("animated_path", "vector_effect_animated"),
        ("gradient", "vector_effect_gradient"),
        ("fill", "vector_effect_paint"),
        ("default_fill", "vector_effect_default"),
        ("rectangle", "vector_effect_rect"),
        ("stroke", "vector_effect_stroke"),
        ("multiple_groups", "vector_effect_groups"),
        ("matte_path_open", "vector_effect_open"),
        ("other_shape", "vector_effect_shape_other"),
    ] {
        if features.contains(&feature) {
            report(out, tag);
        }
    }
    if features.contains(&"stroke") && !features.iter().any(|f| matches!(*f, "gradient" | "fill" | "default_fill")) {
        report(out, "vector_effect_outline_only");
    }
    if let Some(craft_aep::PropNode::Group(contents)) =
        l.properties().and_then(|q| q.find(&["ADBE Root Vectors Group", "ADBE Vector Group", "ADBE Vectors Group"]))
    {
        for (kind, key, stored, linked) in [
            ("ADBE Vector Graphic - Fill", "ADBE Vector Fill Color", "vector_effect_fill_color", "vector_effect_fill_link"),
            ("ADBE Vector Graphic - Stroke", "ADBE Vector Stroke Color", "vector_effect_stroke_color", "vector_effect_stroke_link"),
        ] {
            if let Some(craft_aep::PropNode::Property(prop)) = contents.find(&[kind, key]) {
                report(out, if prop.expression_enabled() == Some(true) { linked } else { stored });
            }
        }
    }
}

fn preview_contours(groups: &[craft_aep::ShapeGroup], out: &mut [(Vec<usize>, Layer)]) -> Vec<Option<(usize, usize)>> {
    let mut choices = vec![];

    for (index, g) in groups.iter().enumerate() {
        use craft_aep::ShapeItem;
        let count = g.items.iter().filter(|v| matches!(v, ShapeItem::Path { .. } | ShapeItem::Rect { .. })).count();
        if count > 1 {
            report(out, "vector_multiple_paths");
        }
        if count == 0 {
            report(out, "vector_missing_path");
        }
        for item in g.items.iter().take(64) {
            let tag = match item {
                ShapeItem::Other { match_name, .. } => match match_name.as_str() {
                    "ADBE Vector Filter - Trim" => "vector_trim_filter",
                    "ADBE Vector Filter - Merge" => "vector_merge_filter",
                    "ADBE Vector Filter - Repeater" => "vector_repeat_filter",
                    "ADBE Vector Filter - Offset" => "vector_offset_filter",
                    "ADBE Vector Shape - Star" => "vector_star_item",
                    "ADBE Vector Shape - Ellipse" => "vector_ellipse_item",
                    "ADBE Vector Group" => "vector_subgroup",
                    "ADBE Vector Graphic - G-Stroke" => "vector_gradient_outline",
                    _ => "vector_group_other",
                },
                ShapeItem::RoundCorners { .. } => "vector_round_item",
                ShapeItem::Fill { color: None, .. } => "vector_empty_fill",
                ShapeItem::Fill { color: Some(c), .. } if c.source != craft_aep::ValueSource::Stored => "vector_fill_dynamic",
                _ => continue,
            };
            report(out, tag);
        }
        if count <= 16 && count + choices.len() <= 16 {
            choices.extend((0..count).map(|n| Some((index, n))));
        } else {
            report(out, "vector_group_limit");
        }
    }
    report(out, "vector_group_candidates");

    choices
}

#[test]
fn contour_selection_retains_group_and_path_indices() {
    use craft_aep::{ShapeGroup, ShapeItem, Tracked, ValueSource};
    let group = |count| ShapeGroup {
        name: None,
        position: Tracked { source: ValueSource::Default, value: [0.; 2] },
        items: (0..count).map(|_| ShapeItem::Path { name: None, paths: vec![] }).collect(),
        details: vec![],
    };
    assert_eq!(preview_contours(&[group(0), group(2), group(1)], &mut []), [Some((1, 0)), Some((1, 1)), Some((2, 0))]);
    assert_eq!(preview_contours(&[group(16), group(1)], &mut []).len(), 16);
    assert!(preview_contours(&[group(17)], &mut []).is_empty());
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
    // Bound source lookups and flattened contours independently. A
    // multi-path preview consumes one source lookup regardless of how
    // many contours it contributes. Keep the same output layer limit.
    let mut sources = 64usize;
    let mut rect_diagnostics = 4usize;
    let mut blur_budget = 64usize;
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
            if blur_budget > 0
                && h.is_effects_enabled()
                && (!solo || h.is_solo())
                && matches!(h.layer_type, LayerType::Shape | LayerType::Text | LayerType::Av)
            {
                blur_budget -= 1;
                for fx in l.effects().iter().filter(|fx| fx.enabled() == Some(true)).take(32) {
                    let tags = match fx.match_name() {
                        "ADBE Gaussian Blur 2" | "ADBE Gaussian Blur" => ["text_blur_gaussian", "vector_blur_gaussian", "av_blur_gaussian"],
                        "ADBE Box Blur2" | "ADBE Box Blur" => ["text_blur_box", "vector_blur_box", "av_blur_box"],
                        "ADBE Fast Blur" => ["text_blur_fast", "vector_blur_fast", "av_blur_fast"],
                        "ADBE Directional Blur" => ["text_blur_directional", "vector_blur_directional", "av_blur_directional"],
                        "ADBE Motion Blur" | "ADBE Motion Blur 2" => ["text_blur_motion", "vector_blur_motion", "av_blur_motion"],
                        _ => continue,
                    };
                    report(
                        out,
                        match h.layer_type {
                            LayerType::Text => tags[0],
                            LayerType::Shape => tags[1],
                            _ => tags[2],
                        },
                    );
                }
            }
            if h.layer_type == LayerType::Shape && (!solo || h.is_solo()) && !h.is_adjustment() {
                if !super::layers::controls_only(l) {
                    report_shape_effects(l, out);
                    if !super::layers::preview_shape(l) {
                        report(out, "vector_effect_stack_blocked");
                        continue;
                    }
                    report(out, "vector_effect_stack_candidate");
                } else if !l.effects().is_empty() {
                    report(out, "vector_control_stack");
                }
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
        if shapes.iter().any(|(id, solid)| !solid && mattes.contains(id)) {
            report(out, "vector_enabled_matte_source");
        }
        for (id, solid) in shapes.into_iter().filter(|(k, _)| !mattes.contains(k)) {
            if sources == 0 || budget == 0 || out.len() >= 64 {
                report(out, "preview_limit");
                return;
            }
            sources -= 1;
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
                let mut choices = vec![None];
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
                        let groups = source.shape_groups();
                        let rectangles = groups.iter().any(|g| g.items.iter().any(|i| matches!(i, craft_aep::ShapeItem::Rect { .. })));
                        let preview = if super::layers::controls_only(source) {
                            rectangles
                                && (super::layers::rectangle(&source).is_none()
                                    || super::layers::group_at(source, 0).is_some_and(super::layers::vector_rect::animated))
                        } else {
                            super::layers::preview_shape(source)
                        };
                        if rectangles
                            && rect_diagnostics > 0
                            && let Some(h) = comp.header()
                        {
                            rect_diagnostics -= 1;
                            for tag in super::layers::vector_rect::diagnose(p, source, &h, duration, preview) {
                                report(out, tag);
                            }
                        }
                        if (1..=16).contains(&groups.len()) && preview {
                            let nested = super::layers::preview_groups(source);
                            for tag in nested.tags {
                                report(out, tag);
                            }
                            choices = preview_contours(&nested.shapes, out);
                        }
                        for (ordinal, group) in groups.iter().take(16).enumerate() {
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
                                        if let Some(owner) = super::layers::group_at(source, ordinal)
                                            && let Err(reason) =
                                                crate::composition::layers::vector_gradient::read(p, source, &h, group, owner, index, &mut tags)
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
                let grid = solid
                    && comp.layers().take(128).find(|l| l.header().is_some_and(|h| h.id == id && h.is_effects_enabled())).is_some_and(|src| {
                        let fx = src.effects();
                        if !fx.iter().any(|e| e.enabled() == Some(true) && e.match_name() == "ADBE Grid") {
                            return false;
                        }
                        report(out, "grid_generator");
                        match super::layers::grid_source(p, src) {
                            Ok(Some(_)) => report(out, "grid_parameters_read"),
                            Err(reason) => report(out, reason),
                            _ => (),
                        }
                        report(out, if behind(&order, &back) { "grid_rear" } else { "grid_front" });
                        if fx.iter().filter(|e| e.enabled() != Some(false)).count() != 1 {
                            report(out, "grid_stack");
                        }
                        if src.header().is_some_and(|h| h.blend_mode != craft_aep::BlendMode::Normal) {
                            report(out, "grid_blend");
                        }
                        if src.track_matte().is_some() || !src.mask_atoms().is_empty() {
                            report(out, "grid_source_clipped");
                        }
                        true
                    });
                if (nested || grid)
                    && let Err(why) = full_canvas(comps, root, &path, grid.then_some(p))
                {
                    if grid {
                        report(out, "grid_coverage_unverified");
                    }
                    report(out, why);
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
                                if matches!(fx.match_name(), "ADBE Grid" | "ADBE Checkerboard" | "ADBE Radio Waves") {
                                    report(
                                        out,
                                        match fx.match_name() {
                                            "ADBE Grid" => "solid_nested_grid",
                                            "ADBE Checkerboard" => "solid_nested_checker",
                                            _ => "solid_nested_waves",
                                        },
                                    );
                                    report(
                                        out,
                                        match why {
                                            "nested_masks" => "pattern_ancestor_mask",
                                            "nested_parent" => "pattern_ancestor_parent",
                                            "nested_matte" => "pattern_ancestor_matte",
                                            _ => "pattern_ancestor_other",
                                        },
                                    );
                                    report(out, if behind(&order, &back) { "pattern_rear" } else { "pattern_front" });
                                    if !source.mask_atoms().is_empty() {
                                        report(out, "pattern_source_mask");
                                    }
                                    if source.header().is_some_and(|h| h.parent_id.is_some()) {
                                        report(out, "pattern_source_parent");
                                    }
                                }
                                report(
                                    out,
                                    match fx.match_name() {
                                        "ADBE Fill" | "ADBE Tint" => "solid_nested_fill",
                                        "ADBE Ramp" => "solid_nested_ramp",
                                        "ADBE Gaussian Blur 2" | "ADBE Fast Blur" | "ADBE Box Blur2" => "solid_nested_blur",
                                        "ADBE Color Control"
                                        | "ADBE Slider Control"
                                        | "ADBE Checkbox Control"
                                        | "ADBE Point Control"
                                        | "ADBE Angle Control" => "solid_nested_control",
                                        "ADBE Geometry2" | "ADBE Transform" => "solid_nested_transform",
                                        "ADBE Glow" | "ADBE Glo2" => "solid_nested_glow",
                                        "ADBE Fractal Noise" | "ADBE Turbulent Noise" => "solid_nested_noise",
                                        "ADBE Grid" | "ADBE Checkerboard" | "ADBE Radio Waves" => "solid_nested_pattern",
                                        "ADBE Stroke" | "ADBE Write-on" => "solid_nested_stroke",
                                        "ADBE Linear Wipe" | "ADBE Radial Wipe" => "solid_nested_wipe",
                                        "ADBE Set Matte" | "ADBE Set Matte2" => "solid_nested_matte_effect",
                                        "ADBE Venetian Blinds" => "solid_nested_blinds",
                                        "ADBE Mirror" | "ADBE Tile" => "solid_nested_repeat",
                                        _ => "solid_nested_other",
                                    },
                                );
                            }
                        }
                    }
                    continue;
                }
                if grid {
                    report(out, "grid_coverage_verified");
                }
                if solid && !behind(&order, &back) {
                    report(out, "solid_foreground");
                    continue;
                }
                // Stable sorting below preserves authored front-to-back order
                // for sibling contours sharing this layer's controls.
                for shape_group in choices {
                    if budget == 0 || out.len() >= 64 {
                        return;
                    }
                    budget -= 1;
                    let scope = graph::Scope { duration, path: Some(&path), dependent: false, shape_group };
                    let mut layers = match graph::flatten(p, comps, root, scope) {
                        Ok(v) => v,
                        Err(e) => {
                            if shape_group.is_some() {
                                report(out, "contour_flatten_failed");
                                report(out, e.code());
                            }
                            if grid {
                                report(out, "grid_projection_failed");
                                report(out, e.code());
                            }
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
                                        R::Mask => "vector_mask_unresolved",
                                        R::ContourTopology
                                        | R::ContourExtent
                                        | R::ContourOpenStroke
                                        | R::ContourStrokeLine
                                        | R::ContourVertices
                                        | R::ContourTransform
                                        | R::ContourKeyBudget => e.code(),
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
                    // Vector animation can begin before the visible composition.
                    // Clip only after all precomposition offsets have been applied.
                    if l.masks.iter_mut().any(|m| m.trim().is_err()) {
                        report(out, "mask_trim_failed");
                        continue;
                    }
                    if grid {
                        let tags = l.omitted_channels();
                        // Partial preview only. A verified nested mask keeps a
                        // rear grid clipped even when an ancestor's rotation
                        // expression must use its stored transform.
                        let estimated = l.omitted_parent_expression()
                            && !stored_spatial_only(&tags)
                            && behind(&order, &back)
                            && !l.masks.is_empty()
                            && tags.contains(&"nested_mask_projected")
                            && tags.contains(&"rotation")
                            && !tags.contains(&"orientation")
                            && !tags.contains(&"solid_parent_opacity_unresolved")
                            && (!tags.contains(&"opacity") || tags.contains(&"solid_parent_opacity_projected"));
                        let mut blocked = false;
                        for (test, code) in [
                            (l.grid().is_none(), "grid_missing"),
                            (tags.contains(&"timing"), "grid_timing"),
                            (l.omitted_parent_expression() && !stored_spatial_only(&tags) && !estimated, "grid_parent_unresolved"),
                            (l.omitted_matte(), "grid_matte_lost"),
                            (!l.matte_omissions().is_empty(), "grid_matte_partial"),
                            (l.literal.skipped_effects, "grid_effect_unresolved"),
                            (!l.masks.is_empty() && !tags.contains(&"nested_mask_projected"), "grid_local_mask"),
                        ] {
                            if test {
                                report(out, code);
                                blocked = true;
                            }
                        }
                        if blocked {
                            report(out, "grid_projection_unverified");
                            continue;
                        }
                        if estimated {
                            l.literal.fx_channels.insert("grid_stored_rotation");
                        }
                        l.literal.fx_channels.insert("grid_projected");
                    }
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
                    let timing = l.omitted_channels().contains(&"timing");
                    let bounded_rect =
                        l.literal.fx_channels.contains("vector_rect_approximate") && l.literal.fx_channels.contains("vector_rect_preview");
                    if timing && bounded_rect {
                        // This small decoration has passed the area and stroke
                        // budget. Retain its stored clock like the text preview.
                        l.literal.fx_channels.insert("vector_rect_stored_clock");
                    }
                    let vector = !solid && l.literal.fx_channels.contains("vector_plate") && !l.masks.is_empty() && (!timing || bounded_rect);
                    // A vector outline becomes the drawing path. Remaining
                    // masks are evaluated as their own coverage stack, just
                    // like an approximate animated matte on a text layer.
                    let projected_rect = l.literal.fx_channels.contains("vector_rect_preview")
                        && l.masks.len() > 1
                        && !l.omitted_matte()
                        && l.masks[1..].iter().all(|m| {
                            !m.keys.is_empty() && matches!(m.mode, "intersect" | "subtract" | "add" | "subtractpair" | "pairadd" | "pairmatte")
                        });
                    if projected_rect {
                        l.literal.fx_channels.insert("vector_rect_matted");
                    }
                    if l.literal.fx_channels.contains("vector_base_geometry")
                        && (!vector
                            || l.omitted_matte()
                            || (!projected_rect
                                && l.matte_omissions().iter().any(|tag| !matches!(*tag, "group_opacity_motion" | "group_opacity_keys")))
                            || l.literal.fx_channels.contains("solid_parent_opacity_unresolved"))
                    {
                        if !vector {
                            report(out, "vector_coverage_geometry");
                        }
                        if l.omitted_matte() {
                            report(out, "vector_coverage_matte");
                            let short = comp.header().map_or(0., |h| f64::from(h.width.min(h.height)));
                            report_vector_loss(&l, out, short);
                        }
                        if l.literal.fx_channels.contains("solid_parent_opacity_unresolved") {
                            report(out, "vector_coverage_opacity");
                        }
                        report(out, "vector_base_coverage_lost");
                        continue;
                    }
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
                        && (path_backdrop
                            || vector
                            || (grid
                                && l.grid().is_some()
                                && !l.omitted_channels().contains(&"timing")
                                && !l.literal.fx_channels.contains("solid_parent_opacity_unresolved"))
                            || (!l.omitted_animation() && (!l.omitted_parent_expression() || stored_parent)))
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
                        out.push((order.clone(), l));
                    } else if solid {
                        report(out, "solid_incomplete");
                    }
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
    assert!(full_canvas(&comps, root, &[h.id], None).is_ok());
    assert!(full_canvas(&comps, root, &[h.id, child.id], None).is_err());
    Ok(())
}
