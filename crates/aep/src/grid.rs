//! Static Grid generator. Semantics and menu labels follow Adobe After Effects Help,
//! [Grid effect](https://helpx.adobe.com/after-effects/desktop/apply-effects-and-animation-presets/list-of-effects/generate-effects.html).
//! No effect-specific parameter ordinals or popup positions are assumed.

use crate::{Effect, EffectParam, Node, ParamKind, ParamValue};

/// A grid in source-layer pixels, with no composited input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid {
    /// Pattern origin from the layer's top-left.
    pub anchor: [f64; 2],
    /// Horizontal and vertical periods.
    pub cell: [f64; 2],
    /// Line thickness. Zero renders no lines.
    pub border: f64,
    /// Straight color with the opacity slider included in alpha.
    pub rgba: [f32; 4],
}

type Read<T> = Result<T, &'static str>;

// Bound the walk before Effect::params allocates names or splits popup labels.
fn bounded(node: Node<'_, '_>, depth: u8, budget: &mut usize) -> Read<()> {
    if depth > 8 || *budget == 0 || node.is_opaque_list() || node.bytes().is_some_and(|b| b.len() > 4096) {
        return Err("grid_limits");
    }
    *budget -= 1;
    for child in node.children() {
        bounded(child, depth + 1, budget)?;
    }
    Ok(())
}

fn number(param: &EffectParam<'_, '_>) -> Read<f64> {
    match param.value() {
        Some(ParamValue::Number(v))
            if v.is_finite() && matches!(param.kind, ParamKind::IntSlider | ParamKind::FloatSlider | ParamKind::FixedSlider) =>
        {
            Ok(v)
        }
        _ => Err("grid_number"),
    }
}

/// Read an enabled, static Grid instance with its own named definitions.
/// Requires layer dimensions, not composition dimensions. Unresolved menus,
/// soft or inverted lines and blends with the source are unsupported.
pub fn grid(effect: &Effect<'_, '_>, width: f64, height: f64) -> Result<Grid, &'static str> {
    read_grid(effect, width, height, None, |_| None)
}

/// Resolve shared Grid definitions and a statically resolved Color controller.
/// For unresolved static formulas use only an explicit instance record
/// for paint, line dimensions or opacity. This is a partial preview.
/// Animated values require a timeline-aware reader.
pub fn project_grid<'f, 'a>(
    project: &crate::Project<'f, 'a>,
    effect: &Effect<'f, 'a>,
    size: [f64; 2],
    resolve: impl Fn(&EffectParam<'f, 'a>) -> Option<[f32; 4]>,
) -> Read<Grid> {
    read_grid(effect, size[0], size[1], Some(project), resolve)
}

fn read_grid<'f, 'a>(
    effect: &Effect<'f, 'a>,
    width: f64,
    height: f64,
    project: Option<&crate::Project<'f, 'a>>,
    resolve: impl Fn(&EffectParam<'f, 'a>) -> Option<[f32; 4]>,
) -> Read<Grid> {
    const LIMIT: f64 = 1_000_000.;
    if effect.match_name() != "ADBE Grid" {
        return Err("grid_effect");
    }
    if ![width, height].iter().all(|&v| v > 0. && v <= LIMIT) {
        return Err("grid_dimensions");
    }
    bounded(effect.chunk(), 0, &mut 512)?;
    if effect.enabled() != Some(true) {
        return Err("grid_disabled");
    }
    let shared = project.is_some() && !effect.has_own_definitions();
    let params = project.map_or_else(|| effect.params(), |p| p.effect_params(effect));
    let mut paint = None;
    if params.is_empty() || params.len() > 64 || (!shared && effect.declared_param_count() != Some(params.len() as u32)) {
        return Err("grid_definitions");
    }
    for (i, p) in params.iter().enumerate() {
        let marker = |v: &EffectParam<'_, '_>| matches!(v.kind, ParamKind::Layer | ParamKind::NoData | ParamKind::GroupStart | ParamKind::GroupEnd);
        if marker(p) {
            continue;
        }
        if p.match_name.is_empty() || params[..i].iter().any(|q| !marker(q) && q.match_name == p.match_name) {
            return Err("grid_duplicate_record");
        }
        if p.is_animated() || p.stored().is_some_and(|v| v.chunk().child(b"Utf8").is_some() && v.expression_enabled() != Some(false)) {
            if project.is_none() {
                return Err("grid_driven");
            }
            if p.name == "Color" && p.kind == ParamKind::Color && !p.is_animated() {
                paint = resolve(p);
                if paint.is_some() || matches!(p.recorded_value(), Some(ParamValue::Argb(_))) {
                    continue;
                }
                return Err("grid_color_link");
            }
            if !p.is_animated()
                && matches!(p.name.as_str(), "Width" | "Height" | "Border" | "Opacity")
                && matches!(p.recorded_value(), Some(ParamValue::Number(_)))
            {
                continue;
            }
            return Err(match p.name.as_str() {
                "Width" | "Height" => "grid_cell_driven",
                "Anchor" | "Corner" => "grid_origin_driven",
                "Border" => "grid_border_driven",
                "Opacity" => "grid_opacity_driven",
                _ => "grid_driven",
            });
        }
        if p.stored().is_some() && p.recorded_value().is_none() {
            return Err("grid_record");
        }
    }
    let get = |name: &str| {
        let mut depth = 0usize;
        let mut named = params.iter().filter(|p| match p.kind {
            ParamKind::GroupStart => {
                depth += 1;
                false
            }
            ParamKind::GroupEnd => {
                depth = depth.saturating_sub(1);
                false
            }
            ParamKind::Layer | ParamKind::NoData => false,
            _ => depth == 0 && p.name == name,
        });
        let first = named.next().ok_or(match name {
            "Anchor" => "grid_anchor",
            "Corner" => "grid_corner",
            "Size From" => "grid_size_missing",
            "Width" => "grid_width",
            "Height" => "grid_height",
            "Border" => "grid_border_missing",
            "Feather" => "grid_feather_missing",
            "Invert Grid" => "grid_invert_missing",
            "Blending Mode" => "grid_blend_missing",
            "Color" => "grid_color_missing",
            "Opacity" => "grid_opacity_missing",
            _ => "grid_missing",
        })?;
        if named.next().is_some() {
            return Err(match name {
                "Width" | "Height" => "grid_duplicate_cell",
                "Opacity" => "grid_duplicate_opacity",
                "Color" => "grid_duplicate_color",
                _ => "grid_duplicate",
            });
        }
        Ok(first)
    };
    let point = |name| {
        let xy = get(name)?.point_px(width, height).ok_or("grid_point")?;
        if !xy.iter().all(|v| v.abs() <= LIMIT) {
            return Err("grid_point");
        }
        Ok(xy)
    };
    let anchor = point("Anchor")?;
    let cell = match get("Size From")?.popup_selected_item() {
        Some("Corner Point") => {
            let corner = point("Corner")?;
            [(corner[0] - anchor[0]).abs(), (corner[1] - anchor[1]).abs()]
        }
        Some("Width Slider") => [number(get("Width")?)?; 2],
        Some("Width & Height Sliders" | "Width and Height Sliders") => [number(get("Width")?)?, number(get("Height")?)?],
        _ => return Err("grid_size"),
    };
    if !cell.iter().all(|&v| (1. / 65536. ..=LIMIT).contains(&v)) {
        return Err("grid_cell");
    }
    let border = number(get("Border")?)?;
    if !(0. ..=LIMIT).contains(&border) {
        return Err("grid_border");
    }
    match get("Feather") {
        Ok(field) if number(field)? == 0. => {}
        Ok(_) => return Err("grid_feather"),
        Err("grid_feather_missing") => zero_feather_group(&params)?,
        Err(e) => return Err(e),
    }
    let invert = match get("Invert Grid") {
        Err("grid_invert_missing") if project.is_some() => get("Invert").or_else(|_| {
            let mut choices = params.iter().filter(|p| p.kind == ParamKind::Checkbox);
            let field = choices.next().ok_or("grid_invert_absent")?;
            if choices.any(|q| q.value() != Some(ParamValue::Bool(false))) {
                return Err("grid_invert_ambiguous");
            }
            Ok(field)
        })?,
        other => other?,
    };
    if invert.value() != Some(ParamValue::Bool(false)) {
        return Err("grid_invert");
    }
    let blend = get("Blending Mode")?;
    match blend.popup_selected_item() {
        Some("None") => {}
        // A borrowed popup has no trustworthy default. In a project
        // preview show the line generator alone, never the carrier.
        None if project.is_some() && blend.borrowed_definition && blend.stored().is_none() => {}
        None => return Err("grid_blend_selection"),
        _ => return Err("grid_blend"),
    }
    let color = get("Color")?;
    let [a, r, g, b] = if let Some([r, g, b, a]) = paint {
        [a, r, g, b].map(f64::from)
    } else {
        let Some(ParamValue::Argb(c)) = color.value() else { return Err("grid_color") };
        c
    };
    if ![a, r, g, b].iter().all(|v| (0. ..=1.).contains(v)) {
        return Err("grid_color");
    }
    let opacity = get("Opacity")?;
    let max = opacity.valid_max().filter(|v| v.is_finite() && *v > 0.).ok_or("grid_scale")?;
    let alpha = number(opacity)? / max;
    if !(0. ..=1.).contains(&alpha) {
        return Err("grid_opacity");
    }
    Ok(Grid { anchor, cell, border, rgba: [r as f32, g as f32, b as f32, (a * alpha) as f32] })
}

// Width and Height also occur inside the Feather section. They
// must never replace the cell dimensions. Reject soft lines until
// the native grid raster supports independent feather distances.
fn zero_feather_group(params: &[EffectParam<'_, '_>]) -> Read<()> {
    let mut groups = params.iter().enumerate().filter(|(_, p)| p.kind == ParamKind::GroupStart && p.name == "Feather");
    let (start, _) = groups.next().ok_or("grid_feather_missing")?;
    if groups.next().is_some() {
        return Err("grid_duplicate");
    }
    let mut fields = 0;
    for p in &params[start + 1..] {
        match p.kind {
            ParamKind::GroupEnd if fields > 0 => return Ok(()),
            ParamKind::GroupStart | ParamKind::GroupEnd => return Err("grid_feather_group"),
            ParamKind::Checkbox | ParamKind::NoData => continue,
            _ if number(p)? == 0. => fields += 1,
            _ => return Err("grid_feather"),
        }
    }
    Err("grid_feather_group")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Body, Chunk, Layer};

    fn name(s: &str) -> Chunk<'static> {
        let mut bytes = s.as_bytes().to_vec();
        bytes.resize(40, 0);
        Chunk::data(*b"tdmn", bytes)
    }

    // Synthetic parameter order and popup positions deliberately differ from
    // the order in Help. Only typed values and names should affect the result.
    fn read(mode: u32, feather: u32, blend: u32, width: f64) -> Read<Grid> {
        let mut part = vec![];
        let params = [
            ("Opacity", 1u32, 50u32, ""),
            ("Color", 5, 0x80ff0000, ""),
            ("Height", 1, 8, ""),
            ("Anchor", 6, 32768, ""),
            ("Border", 1, 3, ""),
            ("Width", 1, 20, ""),
            ("Feather", 13, 0, ""),
            ("Width", 1, feather, ""),
            ("Height", 1, 0, ""),
            ("Feather", 14, 0, ""),
            ("Invert Grid", 4, 0, ""),
            ("Size From", 7, mode, "Width Slider|Corner Point|Width & Height Sliders|Other"),
            ("Blending Mode", 7, blend, "Add|None"),
            ("Corner", 6, 16384, ""),
        ];
        part.push(Chunk::data(*b"parn", (params.len() as u32).to_be_bytes().to_vec()));
        for (i, (label, kind, value, menu)) in params.into_iter().enumerate() {
            let mut pard = vec![0u8; 148];
            pard[12..16].copy_from_slice(&kind.to_be_bytes());
            pard[16..16 + label.len()].copy_from_slice(label.as_bytes());
            pard[56..60].copy_from_slice(&value.to_be_bytes());
            if label == "Corner" {
                pard[60..64].copy_from_slice(&32768u32.to_be_bytes());
            }
            pard[128..132].copy_from_slice(&100u32.to_be_bytes());
            let id = if (6..=9).contains(&i) { format!("Feather-{i}") } else { label.to_owned() };
            part.extend([name(&id), Chunk::data(*b"pard", pard)]);
            if !menu.is_empty() {
                part.push(Chunk { id: *b"pdnm", body: Body::Chunks(vec![Chunk::data(*b"Utf8", menu.as_bytes().to_vec())]), pad: None });
            }
        }
        let values = Chunk::list(*b"tdgp", vec![Chunk::data(*b"tdsb", 1u32.to_be_bytes().to_vec()), name("ADBE Group End")]);
        let sspc = Chunk::list(*b"sspc", vec![Chunk::list(*b"parT", part), values]);
        let defs = Chunk::list(*b"EfdG", vec![Chunk::list(*b"EfDf", vec![name("ADBE Grid"), sspc.clone()])]);
        let fold = Chunk::list(*b"Fold", vec![]);
        let project = crate::Project { fold: (&fold).into(), effect_defs: Some((&defs).into()) };
        // Popup defaults in a borrowed definition may belong to a
        // different instance. The shared instance supplies its own choices.
        let popup = |n: u32| {
            let mut h = vec![0; 124];
            h[3] = 1;
            Chunk::list(
                *b"tdbs",
                vec![
                    Chunk::data(*b"tdsb", 1u32.to_be_bytes().to_vec()),
                    Chunk::data(*b"tdb4", h),
                    Chunk::data(*b"cdat", f64::from(n).to_be_bytes().to_vec()),
                ],
            )
        };
        let choices = Chunk::list(
            *b"tdgp",
            vec![
                Chunk::data(*b"tdsb", 1u32.to_be_bytes().to_vec()),
                name("Size From"),
                popup(mode),
                name("Blending Mode"),
                popup(blend),
                name("ADBE Group End"),
            ],
        );
        let shared = Chunk::list(*b"sspc", vec![Chunk::list(*b"parT", vec![]), choices]);
        let shared = Chunk::list(*b"tdgp", vec![name("ADBE Grid"), shared, name("ADBE Group End")]);
        let shared = Chunk::list(*b"tdgp", vec![name("ADBE Effect Parade"), shared, name("ADBE Group End")]);
        let shared = Chunk::list(*b"Layr", vec![shared]);
        let reused = Layer { chunk: (&shared).into() }.effects();
        let reused = reused.first().ok_or("fixture")?;
        assert_eq!(grid(reused, width, 80.), if width.is_nan() { Err("grid_dimensions") } else { Err("grid_definitions") });
        let parade = Chunk::list(*b"tdgp", vec![name("ADBE Grid"), sspc, name("ADBE Group End")]);
        let root = Chunk::list(*b"tdgp", vec![name("ADBE Effect Parade"), parade, name("ADBE Group End")]);
        let chunk = Chunk::list(*b"Layr", vec![root]);
        let effects = Layer { chunk: (&chunk).into() }.effects();
        let result = grid(effects.first().ok_or("fixture")?, width, 80.);
        assert_eq!(project_grid(&project, reused, [width, 80.], |_| None), result);
        result
    }

    #[test]
    fn named_modes_and_straight_opacity() {
        for (mode, cell) in [(1, [20., 20.]), (2, [50., 40.]), (3, [20., 8.])] {
            assert_eq!(read(mode, 0, 2, 200.), Ok(Grid { anchor: [100., 0.], cell, border: 3., rgba: [1., 0., 0., 64. / 255.] }));
        }
    }

    #[test]
    fn rejects_unrepresentable_modes_and_bad_dimensions() {
        assert_eq!(read(4, 0, 2, 200.), Err("grid_size"));
        assert_eq!(read(1, 1, 2, 200.), Err("grid_feather"));
        assert_eq!(read(1, 0, 1, 200.), Err("grid_blend"));
        assert_eq!(read(1, 0, 2, f64::NAN), Err("grid_dimensions"));
    }
}
