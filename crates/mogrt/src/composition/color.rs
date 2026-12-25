//! Project the color of a uniform text run. Masks and shape alpha are
//! independent. Do not infer a binding from display names or RGB equality.
use super::super::{Content, Layer, controllers, graph, literal};
use craft_aep::{CompHeader, EffectParam, ParamKind, ParamValue as V, Project};

type Source = (u32, u32, usize, usize);
type Color = [f32; 4];
type Paint = (Color, Option<Source>);

impl Layer {
    /// Static linear ramp on an unmasked solid. The native gradient spans
    /// the layer bounds, so source endpoint spacing is approximate.
    pub fn solid_ramp(&self) -> Option<([f32; 4], [f32; 4], f64, f64)> {
        self.literal.ramp
    }
    /// Source composition, layer, zero-based effect slot and stored
    /// parameter index of a directly linked, unmixed text fill.
    pub fn fill_source(&self) -> Option<(u32, u32, usize, usize)> {
        self.literal.fill_source
    }
}

fn literal_color(s: &str) -> Option<Color> {
    let s = s.trim_ascii().trim_end_matches(';').trim_ascii_end();
    let mut parts = s.strip_prefix('[')?.strip_suffix(']')?.split(',');
    let mut out = [1.; 4];
    for (i, component) in out.iter_mut().enumerate() {
        let Some(token) = parts.next() else { return (i == 3).then_some(out) };
        let n = literal::decimal(token.as_bytes())?;
        if !(0.0..=1.0).contains(&n) {
            return None;
        }
        *component = n as f32;
    }
    parts.next().is_none().then_some(out)
}

struct Context<'b, 'f, 'a> {
    p: &'b Project<'f, 'a>,
    owner: craft_aep::Layer<'f, 'a>,

    comps: &'b graph::Index<'f, 'a>,
    slot: usize,
    id: u32,
}

fn expression(x: &EffectParam<'_, '_>) -> bool {
    x.stored().is_some_and(|v| v.expression_enabled() == Some(true))
}
fn static_color(x: &EffectParam<'_, '_>) -> Option<Color> {
    if x.kind != ParamKind::Color || x.is_animated() || expression(x) {
        return None;
    }
    let V::Argb(c) = x.value()? else { return None };
    super::rgba(c)
}
fn number(x: &EffectParam<'_, '_>) -> Option<f64> {
    if x.is_animated() || expression(x) {
        return None;
    }
    let V::Number(n) = x.value()? else { return None };
    n.is_finite().then_some(n)
}

impl Context<'_, '_, '_> {
    fn paint(&self, x: &EffectParam<'_, '_>) -> Result<Paint, &'static str> {
        if !expression(x) {
            let c = static_color(x).ok_or("color_value")?;
            let h = self.owner.header().ok_or("color_layer")?;
            return Ok((c, Some((self.id, h.id, self.slot, x.index))));
        }
        let raw =
            x.stored().and_then(|prop| prop.chunk().child(b"Utf8")).and_then(|n| n.bytes()).filter(|v| v.len() <= 4096).ok_or("color_expression")?;
        let s = std::str::from_utf8(raw).map_err(|_| "color_expression")?;
        if let Some(c) = literal_color(s) {
            return Ok((c, None));
        }
        let (owner, field, slot) = controllers::linked_color(self.p, self.owner, s)?;
        let c = static_color(&field).ok_or("color_target")?;
        let id = owner.header().ok_or("color_layer")?.id;
        let src =
            self.comps.iter().find_map(|(&i, comp)| {
                comp.layers()
                    .take(128)
                    .any(|l| l.chunk().as_chunk().zip(owner.chunk().as_chunk()).is_some_and(|(a, b)| std::ptr::eq(a, b)))
                    .then_some((i, id, slot, field.index))
            });
        Ok((c, src))
    }

    fn ramp(&self, fields: &[EffectParam<'_, '_>], size: [f64; 2]) -> Option<([f32; 4], [f32; 4], f64, f64)> {
        let mut points = fields.iter().filter(|f| f.kind == ParamKind::Point);
        let mut colors = fields.iter().filter(|f| f.kind == ParamKind::Color);
        let mut menus = fields.iter().filter(|f| f.kind == ParamKind::Popup);
        let mut point = || {
            let f = points.next()?;
            if f.is_animated() || expression(f) {
                return None;
            }
            f.point_px(size[0], size[1])
        };
        let (a, b) = (point()?, point()?);
        let first = self.paint(colors.next()?).ok()?.0;
        let last = self.paint(colors.next()?).ok()?.0;
        let menu = menus.next()?;
        if points.next().is_some()
            || colors.next().is_some()
            || menus.next().is_some()
            || menu.is_animated()
            || expression(menu)
            || !menu.popup_selected_item()?.eq_ignore_ascii_case("Linear Ramp")
        {
            return None;
        }
        if fields
            .iter()
            .filter(|f| matches!(f.kind, ParamKind::FloatSlider | ParamKind::IntSlider | ParamKind::FixedSlider))
            .any(|f| number(f) != Some(0.))
        {
            return None;
        }
        let (angle, offset) = ramp_transform(size, a, b)?;
        Some((first, last, angle, offset))
    }

    fn fill(&self, fields: &[EffectParam<'_, '_>]) -> Result<Filter, &'static str> {
        let mut colors = fields.iter().filter(|f| f.kind == ParamKind::Color);
        let c = colors.next().ok_or("fill_color")?;
        if colors.next().is_some() {
            return Err("fill_color");
        }
        let weight = fields
            .iter()
            .find(|f| f.name == "Opacity" && f.kind == ParamKind::FixedSlider)
            .and_then(number)
            .filter(|v| (0.0..=1.).contains(v))
            .ok_or("fill_opacity")?;
        if fields
            .iter()
            .any(|f| f.index > 0 && f.index != c.index && f.name != "Opacity" && (expression(f) || f.is_animated() || f.is_default() == Some(false)))
        {
            return Err("fill_options");
        }
        Ok(Filter::Fill(self.paint(c)?, weight as f32))
    }

    fn tint(&self, fields: &[EffectParam<'_, '_>]) -> Result<Filter, &'static str> {
        let get = |i| fields.iter().find(|x| x.index == i).ok_or("tint_fields");
        let amount = number(get(3)?).filter(|n| (0.0..=100.).contains(n)).ok_or("tint_amount")?;
        Ok(Filter::Tint(self.paint(get(1)?)?, self.paint(get(2)?)?, (amount / 100.) as f32))
    }
}

enum Filter {
    Fill(Paint, f32),
    Tint(Paint, Paint, f32),
}

fn mix(a: Paint, b: Paint, w: f32) -> Paint {
    if w == 0. {
        return a;
    }
    let mut c = a.0;
    for (i, x) in c[..3].iter_mut().enumerate() {
        *x = if w == 1. { b.0[i] } else { *x + (b.0[i] - *x) * w };
    }
    (c, if w == 1. { b.1 } else { None })
}

impl Filter {
    fn apply(&self, src: Paint) -> Paint {
        match *self {
            Self::Fill(col, w) => mix(src, col, w),
            Self::Tint(a, b, w) => {
                let [r, g, bv, _] = src.0;
                // Exact endpoints for black and white. Luma between them
                // approximates the source application's working color space.
                let y = if r == g && r == bv { r } else { (0.299 * r + 0.587 * g + 0.114 * bv).clamp(0., 1.) };
                let mapped = mix(a, b, y);
                let mut result = mix(src, mapped, w);
                if src.1.is_some() && w != 0. {
                    result.1 = None;
                }
                result
            }
        }
    }
}

fn ramp_transform([w, h]: [f64; 2], a: [f64; 2], b: [f64; 2]) -> Option<(f64, f64)> {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let span = dx.hypot(dy);
    if !span.is_finite() || span < 1. {
        return None;
    }
    let (x, y) = (dx / span, dy / span);
    let extent = w * x.abs() + h * y.abs();
    let offset = 50. * ((a[0] + b[0] - w) * x + (a[1] + b[1] - h) * y) / extent;
    (offset.abs() <= 100.).then_some((dy.atan2(dx).to_degrees(), offset))
}

#[test]
fn bounded_ramp_tracks_orientation_and_midpoint() {
    assert_eq!(ramp_transform([200., 100.], [0., 0.], [200., 0.]), Some((0., 0.)));
    assert_eq!(ramp_transform([200., 100.], [100., 25.], [100., 125.]), Some((90., 25.)));
    assert!(ramp_transform([200., 100.], [10., 10.], [10., 10.]).is_none());
}

fn category(name: &str) -> Option<&'static str> {
    Some(match name {
        "ADBE Drop Shadow" => "drop_shadow",
        "ADBE Glo2" | "ADBE Glow" => "glow",
        "ADBE Ramp" | "ADBE 4ColorGradient" => "gradient",
        "ADBE Color Control" => "color_control",
        "ADBE Hue Saturation" | "ADBE Color Balance 2" | "ADBE HUE SATURATION" => "color_adjustment",
        "ADBE Fractal Noise" | "ADBE Turbulent Noise" => "noise_generator",
        "ADBE Stroke" | "ADBE Vegas" => "stroke_effect",
        "ADBE Channel Combiner" | "ADBE Shift Channels" | "ADBE Set Channels" => "channel_mapping",
        "ADBE Linear Color Key" | "ADBE Set Matte2" | "ADBE Set Matte" => "matte_effect",
        "ADBE Gaussian Blur 2" | "ADBE Box Blur2" | "ADBE Directional Blur" | "ADBE Fast Blur" => "blur_effect",
        "ADBE Transform" | "ADBE Geometry2" | "ADBE Geometry" => "transform_effect",
        "ADBE Mirror" | "ADBE Motion Tile" | "ADBE Tile" | "ADBE Offset" => "repetition_effect",
        "ADBE Venetian Blinds" | "ADBE Linear Wipe" | "ADBE Radial Wipe" => "wipe_effect",
        "ADBE Displacement Map" | "ADBE Turbulent Displace" | "ADBE Wave Warp" => "deformation_effect",
        _ => return None,
    })
}

fn style_switch(v: craft_aep::Property<'_, '_>) -> &'static str {
    if v.expression_enabled() == Some(true) {
        return "overlay_switch_formula";
    }
    if v.is_animated() {
        return "overlay_switch_keys";
    }
    match v.static_value().as_deref() {
        Some([1.]) => "overlay_switch_on",
        Some([0.]) => "overlay_switch_off",
        _ => "overlay_switch_unresolved",
    }
}

fn overlay_tags(node: craft_aep::PropNode<'_, '_>, tags: &mut std::collections::BTreeSet<&'static str>) {
    use craft_aep::PropNode;
    let g = match node {
        PropNode::Group(g) => g,
        PropNode::Property(prop) => {
            tags.insert(style_switch(prop));
            return;
        }
        PropNode::Other(_) => {
            tags.insert("overlay_unknown");
            return;
        }
    };
    // PropGroup has raw flags. Only Effect::enabled defines switch
    // semantics, so never infer that an overlay is active from flags.
    tags.insert(match g.flags() {
        Some(0) => "overlay_flags_zero",
        Some(1) => "overlay_flags_one",
        _ => "overlay_flags_other",
    });
    if !matches!(g.get("solidFill/enabled"), Some(PropNode::Property(_))) {
        tags.insert("overlay_switch_unresolved");
    }
    for e in g.entries().into_iter().take(32) {
        let PropNode::Property(v) = e.node else {
            continue;
        };
        tags.insert(match e.match_name.as_str() {
            "solidFill/enabled" => style_switch(v),
            "solidFill/opacity" if v.is_animated() || v.expression_enabled() == Some(true) => "overlay_opacity_driven",
            "solidFill/opacity" => "overlay_opacity",
            "solidFill/mode2" | "solidFill/mode" => "overlay_blend",
            "solidFill/color" if v.expression_enabled() == Some(true) => "overlay_color_formula",
            "solidFill/color" if v.is_animated() => "overlay_color_keys",
            "solidFill/color" if v.flags() == Some(1) => "overlay_color_record",
            "solidFill/color" => "overlay_color_default",
            _ => continue,
        });
    }
}
fn style_tags(owner: craft_aep::Layer<'_, '_>, items: &mut [Layer]) {
    let Some(craft_aep::PropNode::Group(styles)) = owner.properties().and_then(|p| p.get("ADBE Layer Styles")) else { return };
    let mut tags = std::collections::BTreeSet::new();
    for entry in styles.entries().into_iter().take(32) {
        let tag = match entry.match_name.trim_end_matches("/enabled") {
            "solidFill" => {
                overlay_tags(entry.node, &mut tags);
                "style_color_overlay"
            }
            "gradientFill" => "style_gradient_overlay",
            "dropShadow" => "style_shadow",
            "outerGlow" | "innerGlow" => "style_glow",
            "frameFX" => "style_stroke",
            _ => continue,
        };
        tags.insert(tag);
    }
    if tags.contains("style_color_overlay") {
        tags.insert(match styles.flags() {
            Some(0) => "styles_flags_zero",
            Some(1) => "styles_flags_one",
            _ => "styles_flags_other",
        });
    }
    for item in items.iter_mut() {
        item.literal.fx_channels.extend(&tags);
    }
}

fn unresolved_color(p: &Project<'_, '_>, fx: &craft_aep::Effect<'_, '_>) -> Option<&'static str> {
    if matches!(fx.match_name(), "ADBE Fill" | "ADBE Tint" | "ADBE Color Control" | "ADBE Drop Shadow") {
        return None;
    }
    let mut found = false;
    for field in p.effect_params(fx).iter().filter(|f| f.kind == ParamKind::Color).take(64) {
        if expression(field) {
            return Some("unresolved_color_formula");
        }
        if field.is_animated() {
            return Some("unresolved_color_keys");
        }
        found |= field.is_default() == Some(false);
    }
    found.then_some("unresolved_color_effect")
}
impl Context<'_, '_, '_> {
    // No shadow flattening across multiple layers, extra transforms,
    // masking or other active effects. Dynamic projection remains in
    // layers::projected_shadow on the original source clock.
    fn single_shadow(&self, items: &mut [Layer], fields: &[EffectParam<'_, '_>]) -> Result<(), &'static str> {
        let [item] = items else { return Err("shadow_group") };
        if matches!(item.content, Content::Text { shadow: Some(_), .. }) {
            return Err("shadow_present");
        }
        let info = self.owner.header().ok_or("shadow_input")?;
        if info.layer_type == craft_aep::LayerType::Av {
            let comp = self.comps.get(&info.source_id.ok_or("shadow_input")?).ok_or("shadow_input")?;
            if comp.layers().take(129).count() != 1
                || item.composition != info.source_id.ok_or("shadow_input")?
                || !item.masks.is_empty()
                || item.rotation != 0.
                || !item.rotations.is_empty()
                || item.scale != 100.
                || item.horizontal_scale().unwrap_or(100.) != 100.
                || !item.keys.is_empty()
                || !item.horizontal_keys().is_empty()
            {
                return Err("shadow_transform");
            }
        }
        if fields.iter().any(|f| f.is_animated()) {
            return Err("shadow_keyed");
        }
        let field =
            |index| fields.iter().find(|f| f.index == index && f.match_name == format!("ADBE Drop Shadow-{index:04}")).ok_or("shadow_parameter");
        let (color, _) = self.paint(field(1)?).map_err(|_| "shadow_color")?;
        let opacity = number(field(2)?).ok_or("shadow_opacity")? * 100. / 255.;
        let direction = number(field(3)?).ok_or("shadow_angle")?;
        let distance = number(field(4)?).ok_or("shadow_distance")?;
        let softness = number(field(5)?).ok_or("shadow_blur")?;
        let only = field(6)?;
        if expression(only) {
            return Err("shadow_switch");
        }
        let Some(V::Bool(only)) = only.value() else { return Err("shadow_switch") };
        if !(0.0..=100.).contains(&opacity) || direction.abs() > 360. || !(0.0..=1000.).contains(&distance) || !(0.0..=1000.).contains(&softness) {
            return Err("shadow_range");
        }
        let Content::Text { shadow, .. } = &mut item.content else { return Err("shadow_input") };
        *shadow = Some(super::Shadow { color, opacity, only, direction, distance, softness, motion: Default::default() });
        Ok(())
    }
}
pub(in super::super) fn project<'f, 'a>(
    p: &Project<'f, 'a>,
    comps: &graph::Index<'f, 'a>,
    id: u32,
    owner: craft_aep::Layer<'f, 'a>,
    _h: &CompHeader,
    items: &mut [Layer],
) {
    style_tags(owner, items);
    if !owner.header().is_some_and(|h| h.is_effects_enabled()) {
        return;
    }
    let effects = owner.effects();
    if effects.len() > 128 {
        return;
    }
    for (slot, fx) in effects.iter().enumerate() {
        if fx.enabled() != Some(true) {
            continue;
        }
        for tag in [category(fx.match_name()), unresolved_color(p, fx)].into_iter().flatten() {
            for item in items.iter_mut() {
                item.literal.fx_channels.insert(tag);
            }
        }
        if fx.match_name() == "ADBE Ramp" {
            for item in items.iter_mut() {
                let Content::Rectangle { size, .. } = &item.content else { continue };
                if item.composition != id || owner.header().is_none_or(|h| h.id != item.id || h.layer_type != craft_aep::LayerType::Av) {
                    continue;
                }
                let ctx = Context { p, owner, comps, slot, id };
                if effects.iter().filter(|fx| fx.enabled() != Some(false)).count() == 1
                    && let Some(ramp) = ctx.ramp(&p.effect_params(fx), *size)
                {
                    item.literal.ramp = Some(ramp);
                    item.literal.skipped_effects = false;
                    item.literal.fx_channels.insert("solid_linear_ramp");
                } else {
                    item.literal.skipped_animation = true;
                }
            }
            continue;
        }
        if !matches!(fx.match_name(), "ADBE Fill" | "ADBE Tint" | "ADBE Drop Shadow") {
            continue;
        }
        let fields = p.effect_params(fx);
        let ctx = Context { p, owner, comps, slot, id };
        if fx.match_name() == "ADBE Drop Shadow" {
            let alone = effects.iter().enumerate().all(|(i, e)| {
                i == slot
                    || e.enabled() == Some(false)
                    || matches!(
                        e.match_name(),
                        "ADBE Color Control" | "ADBE Slider Control" | "ADBE Checkbox Control" | "ADBE Angle Control" | "ADBE Point Control"
                    )
            });
            let tag = if alone {
                match ctx.single_shadow(items, &fields) {
                    Ok(()) => "shadow_projected",
                    Err(code) => code,
                }
            } else {
                "shadow_stack"
            };
            for item in items.iter_mut() {
                item.literal.fx_channels.insert(tag);
            }
            continue;
        }
        let filter = if fx.match_name() == "ADBE Fill" { ctx.fill(&fields) } else { ctx.tint(&fields) };
        for item in items.iter_mut() {
            let fill = match &mut item.content {
                Content::Text { fill, .. } => fill,
                Content::Rectangle { fill, .. }
                    if item.composition == id && owner.header().is_some_and(|h| h.id == item.id && h.layer_type == craft_aep::LayerType::Av) =>
                {
                    if filter.is_err() {
                        item.literal.skipped_animation = true;
                    }
                    // Solid leaves can only have a validated chain of uniform
                    // Fill or Tint effects. A failed step excludes the plate.
                    item.literal.skipped_effects = false;
                    fill
                }
                _ => continue,
            };
            let code = match &filter {
                Ok(f) => {
                    (*fill, item.literal.fill_source) = f.apply((*fill, item.literal.fill_source));
                    match f {
                        Filter::Fill(..) => "fill_projected",
                        Filter::Tint(..) => "tint_projected",
                    }
                }
                Err(reason) => {
                    item.literal.fill_source = None;
                    *reason
                }
            };
            item.literal.fx_channels.insert(code);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Filter, literal_color};
    #[test]
    fn literal_colors_reject_suffixes_and_preserve_transparency() {
        assert_eq!(literal_color(" [0, 1, 0.25]; "), Some([0., 1., 0.25, 1.]));
        for bad in ["[1,0,0];x", "[1,2,0]", "[0,1]", "[1,0,0,0,0]"] {
            assert!(literal_color(bad).is_none());
        }
        let src = ([0., 1., 0., 0.5], None);
        let target = ([1., 0., 0., 0.], Some((1, 2, 0, 1)));
        assert_eq!(Filter::Fill(target, 0.5).apply(src), ([0.5, 0.5, 0., 0.5], None));
        assert_eq!(Filter::Fill(target, 1.).apply(src), ([1., 0., 0., 0.5], target.1));
    }
    #[test]
    fn tint_only_binds_exact_endpoints() {
        let a = ([1., 0., 0., 0.], Some((1, 2, 0, 1)));
        let b = ([0., 0., 1., 0.], Some((1, 2, 1, 1)));
        let f = Filter::Tint(a, b, 1.);
        assert_eq!(f.apply(([1.; 4], None)), ([0., 0., 1., 1.], b.1));
        assert_eq!(f.apply(([0.5; 4], None)), ([0.5, 0., 0.5, 0.5], None));
        assert_eq!(f.apply(([0.; 4], None)), a);
    }
}

#[test]
fn typed_shadow_matches_the_original_single_text_effect() -> Result<(), crate::composition::Reason> {
    use crate::composition::{Reason, decode};
    let Some(dir) = craft_testkit::corpus::pinned(Some("CRAFT_MOGRT"), include_str!("../../tests/it/local.tsv")) else {
        return Ok(());
    };
    let data = std::fs::read(dir.join("01-lower-third.mogrt")).map_err(|_| Reason::Graph)?;
    let report = crate::read(data.into(), &crate::Options::default()).map_err(|_| Reason::Graph)?;
    let mut decoded = decode(&report).map_err(|_| Reason::Graph)?;
    let Some(crate::Project::Aep { bytes, .. }) = &report.template.project else { return Err(Reason::Graph) };
    let file = craft_aep::parse(bytes).map_err(|_| Reason::Graph)?;
    let project = Project::new(&file).ok_or(Reason::Graph)?;
    let (id, comps) = graph::index(&project, &report.template).ok_or(Reason::Graph)?;
    let comp = comps.get(&id).ok_or(Reason::Graph)?;
    let owner = comp.layers().find(|l| l.effects().iter().any(|e| e.match_name() == "ADBE Drop Shadow")).ok_or(Reason::Effect)?;
    let item = decoded.layers.iter_mut().find(|l| matches!(&l.content, Content::Text { shadow: Some(_), .. })).ok_or(Reason::Effect)?;
    let Content::Text { shadow, .. } = &mut item.content else { return Err(Reason::Text) };
    let expected = shadow.take().ok_or(Reason::Effect)?;
    self::project(&project, &comps, id, owner, &comp.header().ok_or(Reason::Graph)?, std::slice::from_mut(item));
    let Content::Text { shadow: Some(actual), .. } = &item.content else { return Err(Reason::Effect) };
    assert_eq!(actual.color, expected.color);
    assert!((actual.opacity - expected.opacity).abs() < 1e-6);
    assert_eq!(
        (actual.distance, actual.direction, actual.softness, actual.only),
        (expected.distance, expected.direction, expected.softness, expected.only)
    );
    Ok(())
}
