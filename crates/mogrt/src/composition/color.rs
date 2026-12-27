//! Project the color of a uniform text run. Masks and shape alpha are
//! independent. Do not infer a binding from display names or RGB equality.
use super::super::{Content, Layer, controllers, graph, literal};
use craft_aep::{CompHeader, EffectParam, ParamKind, ParamValue as V, Project};

type Source = (u32, u32, usize, usize);
type Color = [f32; 4];
type Paint = (Color, Option<Source>);

#[path = "glow.rs"]
mod glow;
#[path = "hsl.rs"]
mod hsl;

impl Layer {
    /// Controller identity for the RGB of an accepted single shadow.
    pub fn shadow_source(&self) -> Option<Source> {
        self.literal.shadow_source
    }
    /// Preserve a text animator color division across live swatch changes.
    pub fn radial_divisor(&self) -> Option<f64> {
        self.literal.radial_divisor
    }
    /// Color, light source in layer pixels, opacity percent, softness,
    /// shadow only, projection distance and normalized color influence.
    pub fn radial_shadow(&self) -> Option<literal::RadialShadow> {
        self.literal.radial_shadow
    }
    /// Glow A color, radius in layer pixels, gain and normalized threshold.
    pub fn glow(&self) -> Option<([f32; 4], f64, f64, f64)> {
        self.literal.glow
    }
    /// Second color for an active two-color glow.
    pub fn glow_end(&self) -> Option<[f32; 4]> {
        self.literal.glow_end
    }
    /// Source composition, layer, effect and parameter for colors A and B.
    pub fn glow_sources(&self) -> [Option<(u32, u32, usize, usize)>; 2] {
        self.literal.glow_sources
    }

    /// Controller, original color and midtone contributions to flat fill and stroke.
    pub fn midtone(&self) -> Option<(Source, Color, [f32; 2])> {
        self.literal.midtone
    }
    /// Contribution of the linked Tritone midtone to each projected RGB
    /// stop, including generated half-luma breaks. Independent of opacity.
    pub fn midtone_weights(&self) -> &[f32] {
        &self.literal.gradient_weights
    }
    /// Linked solid overlay RGB. Its opacity belongs to the style.
    pub fn overlay_source(&self) -> Option<Source> {
        self.literal.overlay_source
    }
    /// Exact source identities for unmixed ramp endpoints.
    pub fn ramp_sources(&self) -> [Option<(u32, u32, usize, usize)>; 2] {
        self.literal.ramp_sources
    }
    /// Center and edge colors, layer-local center and radius in pixels.
    pub fn solid_radial(&self) -> Option<literal::RadialRamp> {
        self.literal.radial
    }
    /// Static linear ramp on an unmasked solid. The native gradient spans
    /// the layer bounds, so source endpoint spacing is approximate.
    pub fn solid_ramp(&self) -> Option<([f32; 4], [f32; 4], f64, f64)> {
        self.literal.ramp
    }
    /// Source composition, layer, zero-based effect slot and stored
    /// parameter index of a directly linked, unmixed text fill.
    pub fn stroke_source(&self) -> Option<Source> {
        self.literal.stroke_source
    }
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
        let value = token.trim_ascii();
        let n = if value.starts_with('.') && value.len() <= 31 {
            literal::decimal(format!("0{value}").as_bytes())?
        } else {
            literal::decimal(value.as_bytes())?
        };
        if !(0.0..=1.0).contains(&n) {
            return None;
        }
        *component = n as f32;
    }
    parts.next().is_none().then_some(out)
}

enum Ramp {
    Linear(Paint, Paint, f64, f64),
    Radial(Paint, Paint, [f64; 2], f64),
}
fn radial_radius(a: [f64; 2], b: [f64; 2]) -> Option<f64> {
    let radius = (b[0] - a[0]).hypot(b[1] - a[1]);
    (a.iter().all(|v| v.abs() <= 1_000_000.) && (0.001..=1_000_000.).contains(&radius)).then_some(radius)
}
#[test]
fn radial_distance_uses_layer_pixels() {
    assert_eq!(radial_radius([10., 50.], [40., 90.]), Some(50.));
    assert_eq!(radial_radius([10., 50.], [10., 50.]), None);
    assert_eq!(radial_radius([10., 50.], [f64::NAN, 50.]), None);
}
struct Context<'b, 'f, 'a> {
    p: &'b Project<'f, 'a>,
    owner: craft_aep::Layer<'f, 'a>,

    comps: &'b graph::Index<'f, 'a>,
    slot: usize,
    id: u32,
}

// A style's controls remain addressable even when its composite is disabled.
// Restrict lookups to literal paths on the current layer.
fn animator_selector(body: &str) -> Option<(&str, bool)> {
    let body = body.trim_end_matches(char::from(0)).trim_ascii_end().trim_end_matches(';').trim_ascii_end();
    let path = body.strip_prefix("thisLayer.").unwrap_or(body);
    let path = path.strip_suffix(".value").unwrap_or(path);
    let name = path.strip_prefix("text.animator(")?.strip_suffix(").property.fillColor")?.trim_ascii();
    if let Some(q @ ('"' | '\'')) = name.chars().next() {
        let inner = name.strip_prefix(q)?.strip_suffix(q)?;
        if inner.is_empty() || inner.len() > 256 || inner.contains([q, '\\']) || inner.chars().any(char::is_control) {
            return None;
        }
        return Some((inner, false));
    }
    (name.bytes().all(|b| b.is_ascii_digit()) && (1..=32).contains(&name.parse::<usize>().ok()?)).then_some((name, true))
}
#[test]
fn animator_selector_checks_full_path() {
    assert_eq!(animator_selector("thisLayer.text.animator('Ink').property.fillColor.value"), Some(("Ink", false)));
    assert_eq!(animator_selector("text.animator(1).property.fillColor"), Some(("1", true)));
    for s in ["text.animator(name).property.fillColor", "text.animator('Ink').property.fillColor * 2", "text.animator('Ink').property.strokeColor"] {
        assert!(animator_selector(s).is_none());
    }
}
fn style_color_path(body: &str) -> Option<(&'static str, &'static str)> {
    let path = body.strip_prefix("thisLayer.").unwrap_or(body);
    let path = path.strip_suffix(".value").unwrap_or(path);
    Some(match path {
        "layerStyle.dropShadow.color" => ("dropShadow/enabled", "dropShadow/color"),
        "layerStyle.colorOverlay.color" => ("solidFill/enabled", "solidFill/color"),
        "layerStyle.outerGlow.color" => ("outerGlow/enabled", "outerGlow/color"),
        "layerStyle.innerGlow.color" => ("innerGlow/enabled", "innerGlow/color"),
        _ => return None,
    })
}
#[test]
fn shadow_style_paths_require_a_local_whole_rgb_property() {
    assert_eq!(style_color_path("thisLayer.layerStyle.dropShadow.color.value"), Some(("dropShadow/enabled", "dropShadow/color")));
    assert_eq!(style_color_path("layerStyle.colorOverlay.color"), Some(("solidFill/enabled", "solidFill/color")));
    for s in [
        "parent.layerStyle.dropShadow.color",
        "layerStyle.dropShadow.color[1]",
        "thisLayer.layerStyle.dropShadow.color * 2",
        "layerStyle.dropShadow.color.valueAtTime(1)",
    ] {
        assert!(style_color_path(s).is_none());
    }
}

fn expression(x: &EffectParam<'_, '_>) -> bool {
    x.stored().is_some_and(|v| v.expression_enabled() == Some(true))
}
pub(super) fn static_color(x: &EffectParam<'_, '_>) -> Option<Color> {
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
    // Color controls use different native units. Resolve only typed constant
    // sliders and validate the range at each use site.
    fn constant_slider(&self, x: &EffectParam<'_, '_>) -> Option<f64> {
        if x.is_animated() || !matches!(x.kind, ParamKind::IntSlider | ParamKind::FixedSlider | ParamKind::FloatSlider) {
            return None;
        }
        if !expression(x) {
            return number(x);
        }
        let h = self.comps.get(&self.id)?.header()?;
        let (v, _) = controllers::glow_scalar(self.p, self.owner, &h, x).ok()?;
        v.is_finite().then_some(v)
    }

    fn paint(&self, x: &EffectParam<'_, '_>) -> Result<Paint, &'static str> {
        if !expression(x) {
            let c = static_color(x).ok_or("color_value")?;
            let h = self.owner.header().ok_or("color_layer")?;
            return Ok((c, Some((self.id, h.id, self.slot, x.index))));
        }
        let raw =
            x.stored().and_then(|prop| prop.chunk().child(b"Utf8")).and_then(|n| n.bytes()).filter(|v| v.len() <= 4096).ok_or("color_expression")?;
        let s = std::str::from_utf8(raw).map_err(|_| "color_expression")?;
        if let Some(body) = controllers::clean_color_expression(s) {
            if matches!(body.as_str(), "value" | "thisProperty.value")
                && !x.is_animated()
                && let Some(V::Argb(raw)) = x.recorded_value()
            {
                let c = super::rgba(raw).ok_or("color_value")?;
                return Ok((c, Some((self.id, self.owner.header().ok_or("color_layer")?.id, self.slot, x.index))));
            }
            if let Some((name, ordinal)) = animator_selector(&body) {
                use craft_aep::PropNode::{Group, Property};
                let Some(Group(g)) = self.owner.properties().and_then(|root| root.find(&["ADBE Text Properties", "ADBE Text Animators"])) else {
                    return Err("shadow_text_group");
                };
                let entries = g.entries();
                if entries.len() > 32 {
                    return Err("shadow_text_limit");
                }
                let mut matches = entries.iter().enumerate().filter_map(|(i, e)| match e.node {
                    Group(v) if if ordinal { Some(i + 1) == name.parse().ok() } else { v.user_name().as_deref() == Some(name) } => Some(v),
                    _ => None,
                });
                let animator = matches.next().ok_or("shadow_text_name")?;
                if matches.next().is_some() {
                    return Err("shadow_text_duplicate");
                }
                let Some(Property(prop)) = animator.find(&["ADBE Text Animator Properties", "ADBE Text Fill Color"]) else {
                    return Err("shadow_text_fill");
                };
                if prop.is_animated() {
                    return Err("shadow_text_keys");
                }
                if prop.expression_enabled() != Some(true) {
                    return Err("shadow_text_static");
                }
                return self.formula_color(&prop.expression().filter(|s| s.len() <= 4096).ok_or("shadow_text_expression")?);
            }
            if let Some((group, key)) = style_color_path(&body) {
                let Some(craft_aep::PropNode::Property(prop)) =
                    self.owner.properties().and_then(|root| root.find(&["ADBE Layer Styles", group, key]))
                else {
                    return Err("color_style_target");
                };
                if prop.is_animated() {
                    return Err("color_style_keyed");
                }
                if prop.expression_enabled() == Some(true) {
                    let src = prop.expression().filter(|s| s.len() <= 4096).ok_or("color_style_expression")?;
                    // A style link may terminate in a controller or a literal.
                    // No recursive style lookups.
                    return self.formula_color(&src);
                }
                let raw = prop.static_value().ok_or("color_style_target")?;
                let [_, r, g, b] = raw.as_slice() else { return Err("color_style_channels") };
                let c = [(*r / 255.) as f32, (*g / 255.) as f32, (*b / 255.) as f32, 1.];
                if !c.iter().all(|x| (0.0..=1.).contains(x)) {
                    return Err("color_style_range");
                }
                return Ok((c, None));
            }
        }
        self.formula_color(s)
    }
    fn formula_color(&self, s: &str) -> Result<Paint, &'static str> {
        if let Some(c) = literal_color(s) {
            return Ok((c, None));
        }
        if s.contains("hslToRgb") {
            let body = controllers::clean_color_expression(s).ok_or("color_hsl_outer_alias")?;
            let c = hsl::resolve(&body, |src| {
                let (_, f, _) = controllers::linked_color(self.p, self.owner, src)?;
                static_color(&f).ok_or("color_hsl_target")
            })?;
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

    fn ramp(
        &self,
        fields: &[EffectParam<'_, '_>],
        size: [f64; 2],
        original: Color,
        tags: &mut std::collections::BTreeSet<&'static str>,
    ) -> Result<Ramp, &'static str> {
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
        let a = point().ok_or("solid_ramp_point")?;
        let b = point().ok_or("solid_ramp_point")?;
        let first = self.paint(colors.next().ok_or("solid_ramp_fields")?)?;
        let last = self.paint(colors.next().ok_or("solid_ramp_fields")?)?;
        let menu = menus.next().ok_or("solid_ramp_menu")?;
        if points.next().is_some() || colors.next().is_some() || menus.next().is_some() {
            return Err("solid_ramp_fields");
        }
        if menu.is_animated() || expression(menu) {
            return Err("solid_ramp_shape_driven");
        }
        let shape = menu.popup_selected_item().ok_or("solid_ramp_menu")?;
        let radial = shape.eq_ignore_ascii_case("Radial Ramp");
        if !radial && !shape.eq_ignore_ascii_case("Linear Ramp") {
            return Err("solid_ramp_shape");
        }
        let mut blend = None;
        for f in fields.iter().filter(|f| matches!(f.kind, ParamKind::FloatSlider | ParamKind::IntSlider | ParamKind::FixedSlider)) {
            let v = self.constant_slider(f).ok_or("solid_ramp_mix_driven")?;
            // Ramp's two controls have distinct stored units. A borrowed
            // definition may be localized, so the typed ranges disambiguate.
            if f.name.eq_ignore_ascii_case("Ramp Scatter") || f.valid_max() == Some(512.) {
                if v != 0. {
                    tags.insert("solid_ramp_scatter_approximate");
                }
            } else if f.name.eq_ignore_ascii_case("Blend With Original") || f.valid_max() == Some(1.) {
                let Some(max) = f.valid_max().filter(|max| matches!(*max, 1. | 100.)) else { return Err("solid_ramp_blend_units") };
                if !(0.0..=max).contains(&v) || blend.replace((v / max) as f32).is_some() {
                    return Err("solid_ramp_blend_range");
                }
            } else if v != 0. {
                return Err("solid_ramp_mix_unknown");
            }
        }
        let blend = blend.unwrap_or(0.);
        if blend > 0. {
            tags.insert("solid_ramp_blend");
        }
        let first = mix(first, (original, None), blend);
        let last = mix(last, (original, None), blend);
        if radial {
            return Ok(Ramp::Radial(first, last, a, radial_radius(a, b).ok_or("solid_ramp_bounds")?));
        }
        let (angle, offset) = ramp_transform(size, a, b).ok_or("solid_ramp_bounds")?;
        Ok(Ramp::Linear(first, last, angle, offset))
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
            .and_then(|x| self.constant_slider(x))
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

    // AEP calibration 718 stores highlights, midtones, shadows, then
    // Blend With Original in percent. Only use the complete typed set.
    fn tritone(&self, fields: &[EffectParam<'_, '_>]) -> Result<Filter, &'static str> {
        let get = |index| fields.iter().find(|f| f.index == index && f.match_name == format!("ADBE Tritone-{index:04}")).ok_or("tritone_fields");
        let color = |i| {
            let field = get(i)?;
            if field.kind != ParamKind::Color {
                return Err("tritone_type");
            }
            self.paint(field)
        };
        let blend = self.constant_slider(get(4)?).filter(|n| (0.0..=100.).contains(n)).ok_or("tritone_blend")?;
        Ok(Filter::Tritone(color(3)?, color(2)?, color(1)?, 1. - (blend / 100.) as f32))
    }

    fn tint(&self, fields: &[EffectParam<'_, '_>]) -> Result<Filter, &'static str> {
        let get = |i| fields.iter().find(|x| x.index == i).ok_or("tint_fields");
        let amount = self.constant_slider(get(3)?).filter(|n| (0.0..=100.).contains(n)).ok_or("tint_amount")?;
        Ok(Filter::Tint(self.paint(get(1)?)?, self.paint(get(2)?)?, (amount / 100.) as f32))
    }
}

enum Filter {
    Fill(Paint, f32),
    Tint(Paint, Paint, f32),
    Tritone(Paint, Paint, Paint, f32),
}

fn luma([r, g, b, _]: Color) -> f32 {
    if r == g && g == b { r } else { (0.299 * r + 0.587 * g + 0.114 * b).clamp(0., 1.) }
}

fn mid_weight(color: Color) -> f32 {
    let y = luma(color);
    1. - (2. * y - 1.).abs()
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
    // Encoded RGB and luma vary linearly between shape stops. Tritone is
    // piecewise linear with a break at half luma. Transforming endpoints
    // alone drops the middle palette color on black-to-white gradients.
    fn map_stops(&self, stops: &mut literal::GradientStops) -> Vec<f32> {
        let Self::Tritone(_, mid, _, w) = *self else { return Vec::new() };
        let mut weights = Vec::with_capacity(stops.len());
        if w > 0. && stops.len() < 64 {
            let mut mapped = Vec::with_capacity(stops.len());
            for pair in stops.windows(2) {
                let ((p, a), (q, b)) = (pair[0], pair[1]);
                mapped.push((p, self.apply((a, None)).0));
                weights.push(mid_weight(a) * w);
                let (lo, hi) = (luma(a), luma(b));
                if p < q && lo.min(hi) < 0.5 && lo.max(hi) > 0.5 {
                    let u = (0.5 - lo) / (hi - lo);
                    let at = p + (q - p) * f64::from(u);
                    let src = std::array::from_fn(|i| a[i] * (1. - u) + b[i] * u);
                    mapped.push((at, mix((src, None), mid, w).0));
                    weights.push(w);
                }
            }
            // Keep every authored stop if extra breaks would exceed the
            // native renderer's stop budget. Alpha tracks stay independent.
            if let Some(&(p, c)) = stops.last()
                && mapped.len() < 64
            {
                mapped.push((p, self.apply((c, None)).0));
                weights.push(mid_weight(c) * w);
                *stops = mapped;
                return weights;
            }
            weights.clear();
        }
        for (_, c) in stops {
            weights.push(mid_weight(*c) * w);
            *c = self.apply((*c, None)).0;
        }
        weights
    }

    fn apply(&self, src: Paint) -> Paint {
        match *self {
            Self::Fill(col, w) => mix(src, col, w),
            Self::Tritone(dark, mid, light, w) => {
                let y = luma(src.0);
                let (a, b, t) = if y < 0.5 { (dark, mid, y * 2.) } else { (mid, light, y * 2. - 1.) };
                mix(src, mix(a, b, t), w)
            }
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
        "ADBE Tritone" | "ADBE Colorama" => "color_palette",
        "ADBE Solid Composite" => "solid_composite_effect",
        "ADBE Change To Color" | "ADBE Change Color" => "color_replace",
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

fn overlay_tags(switch_group: bool, node: craft_aep::PropNode<'_, '_>, tags: &mut std::collections::BTreeSet<&'static str>) {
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
    // Only the exact style switch group has verified eye semantics.
    tags.insert(match g.flags() {
        Some(0) => "overlay_flags_zero",
        Some(1) => "overlay_flags_one",
        _ => "overlay_flags_other",
    });
    if switch_group {
        tags.insert(match g.flags() {
            Some(1) => "overlay_switch_on",
            Some(0 | 2) => "overlay_switch_off",
            _ => "overlay_switch_unresolved",
        });
    } else if !matches!(g.get("solidFill/enabled"), Some(PropNode::Property(_))) {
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
fn selector_value(name: &str, value: &[f64], advanced: bool) -> Result<(), &'static str> {
    match (name, value) {
        ("ADBE Text Percent Start" | "ADBE Text Percent Offset", [0.]) => Ok(()),
        ("ADBE Text Percent End" | "ADBE Text Selector Max Amount", [100.]) => Ok(()),
        ("ADBE Text Range Units" | "ADBE Text Range Mode" | "ADBE Text Range Shape", [1.]) => Ok(()),
        ("ADBE Text Percent Start" | "ADBE Text Percent End" | "ADBE Text Percent Offset", _) => Err("animator_selector_range"),
        ("ADBE Text Index Start" | "ADBE Text Index End" | "ADBE Text Index Offset", _) => Err("animator_selector_index"),
        _ => Err(if advanced { "animator_selector_advanced" } else { "animator_selector_unknown" }),
    }
}
#[test]
fn text_selector_rejects_partial_ranges_and_unknown_modifiers() {
    assert!(selector_value("ADBE Text Percent Start", &[0.], false).is_ok());
    assert!(selector_value("ADBE Text Percent End", &[100.], false).is_ok());
    for (name, x) in [
        ("ADBE Text Percent Start", 5.),
        ("ADBE Text Percent End", 99.),
        ("ADBE Text Percent Offset", 10.),
        ("ADBE Text Index End", 100.),
        ("ADBE Text Selector Max Amount", 37.),
        ("ADBE Text Range Shape", 2.),
        ("unknown", 1.),
    ] {
        assert!(selector_value(name, &[x], false).is_err());
    }
}
fn default_range(group: craft_aep::PropGroup<'_, '_>) -> Result<(), &'static str> {
    use craft_aep::PropNode::{Group, Property};
    let Some(Group(selectors)) = group.get("ADBE Text Selectors") else { return Err("animator_selectors_missing") };
    let entries = selectors.entries();
    let [selector] = entries.as_slice() else { return Err("animator_selector_count") };
    if selector.match_name != "ADBE Text Selector" {
        return Err("animator_selector_kind");
    }
    let Group(range) = selector.node else { return Err("animator_selector_type") };
    let mut groups = vec![(range, false)];
    let mut budget = 64usize;
    while let Some((g, advanced)) = groups.pop() {
        for entry in g.entries() {
            budget = budget.checked_sub(1).ok_or("animator_selector_limit")?;
            if let Group(sub) = entry.node
                && !advanced
                && entry.match_name == "ADBE Text Range Advanced"
            {
                groups.push((sub, true));
                continue;
            }
            let Property(v) = entry.node else { return Err("animator_selector_other") };
            if v.expression_enabled() == Some(true) || v.is_animated() {
                return Err("animator_selector_driven");
            }
            if v.flags() == Some(3) {
                continue;
            }
            let value = v.static_value().ok_or("animator_selector_unreadable")?;
            selector_value(&entry.match_name, &value, advanced)?;
        }
    }
    Ok(())
}
fn animator_color(ctx: &Context<'_, '_, '_>, animators: craft_aep::PropGroup<'_, '_>, items: &mut [Layer]) -> Result<(), &'static str> {
    use craft_aep::PropNode::{Group, Property};
    let entries = animators.entries();
    let [entry] = entries.as_slice() else { return Err("animator_fill_multiple") };
    let Group(group) = entry.node else { return Err("animator_group") };
    let Some(Group(props)) = group.get("ADBE Text Animator Properties") else { return Err("animator_properties") };
    let Some(Property(prop)) = props.get("ADBE Text Fill Color") else { return Err("animator_color") };
    if props.entries().len() != 1 || prop.is_animated() {
        return Err("animator_fill_stack");
    }
    let expr = prop.expression().filter(|s| s.len() <= 4096).ok_or("animator_expression")?;
    let (color, source) = ctx.formula_color(&expr)?;
    default_range(group)?;
    let id = ctx.owner.header().ok_or("animator_owner")?.id;
    let [item] = items else { return Err("animator_scope") };
    if item.composition != ctx.id || item.id != id {
        return Err("animator_scope");
    }
    let Content::Text { fill, .. } = &mut item.content else { return Err("animator_scope") };
    fill[..3].copy_from_slice(&color[..3]);
    item.literal.fill_source = source;
    Ok(())
}
// aep-format §3.12b, cases 950–960 and 988. The switch is the group
// itself. An absent child called "enabled" is normal in this layout.
fn shape_overlay(ctx: &Context<'_, '_, '_>, g: craft_aep::PropGroup<'_, '_>) -> Result<(Paint, &'static str), &'static str> {
    use craft_aep::PropNode::Property;
    let scalar = |key, default| match g.get(key) {
        None => Some(default),
        Some(Property(v)) if !v.is_animated() && v.expression_enabled() != Some(true) => match v.static_value()?.as_slice() {
            [x] => Some(*x),
            _ => None,
        },
        _ => None,
    };
    if g.get("solidFill/mode").is_some() {
        return Err("shape_overlay_blend_unknown");
    }
    let mode = match scalar("solidFill/mode2", 1.) {
        Some(1.) => "normal",
        Some(5.) => "multiply",
        Some(11.) => "screen",
        Some(16.) => "overlay",
        Some(29.) => "color",
        _ => return Err("shape_overlay_blend_unknown"),
    };
    let alpha = scalar("solidFill/opacity", 100.).filter(|x| (0.0..=100.).contains(x)).ok_or("shape_overlay_opacity_unknown")?;
    let Some(Property(prop)) = g.get("solidFill/color") else { return Err("shape_overlay_color_missing") };
    if prop.is_animated() {
        return Err("shape_overlay_keys");
    }
    let (mut color, source) = if prop.expression_enabled() == Some(true) {
        ctx.formula_color(&prop.expression().ok_or("shape_overlay_expression")?).map_err(|_| "shape_overlay_expression")?
    } else {
        let values = prop.static_value().ok_or("shape_overlay_unknown")?;
        let [_, r, g, b] = values.as_slice() else { return Err("shape_overlay_unknown") };
        ([(*r / 255.) as f32, (*g / 255.) as f32, (*b / 255.) as f32, 1.], None)
    };
    color[3] = (alpha / 100.) as f32;
    if !color.iter().all(|x| (0.0..=1.).contains(x)) {
        return Err("shape_overlay_range");
    }
    Ok(((color, source), mode))
}
fn text_ramp(g: craft_aep::PropGroup<'_, '_>) -> Result<(literal::GradientStops, [f64; 7]), &'static str> {
    let mut stops = craft_aep::style_gradient_stops(g)?;
    let read = |key, default| match g.get(key) {
        None => Ok(default),
        Some(craft_aep::PropNode::Property(p)) if !p.is_animated() && p.expression_enabled() != Some(true) => {
            p.static_value().and_then(|v| v.first().copied()).filter(|x| x.is_finite()).ok_or("style_ramp_unknown")
        }
        _ => Err("style_ramp_dynamic"),
    };
    let kind = read("gradientFill/type", 1.)?;
    if !matches!(kind, 1. | 2. | 4.) {
        return Err("style_ramp_type");
    }
    let mode = read("gradientFill/mode2", 1.)?;
    if !matches!(mode, 1. | 5. | 11. | 13. | 16. | 17. | 18. | 29.) {
        return Err("style_ramp_blend");
    }
    if read("gradientFill/align", 1.)? != 1. {
        return Err("style_ramp_canvas");
    }
    let [x, y] = match g.get("gradientFill/offset") {
        None => [0., 0.],
        Some(craft_aep::PropNode::Property(p)) if !p.is_animated() && p.expression_enabled() != Some(true) => {
            let v = p.static_value().ok_or("style_ramp_offset")?;
            let [x, y] = v.as_slice() else { return Err("style_ramp_offset") };
            if !(x.abs() <= 1000. && y.abs() <= 1000.) {
                return Err("style_ramp_offset");
            }
            [*x, *y]
        }
        _ => return Err("style_ramp_offset"),
    };
    let angle = read("gradientFill/angle", 90.)?;
    let scale = read("gradientFill/scale", 100.)?;
    let opacity = read("gradientFill/opacity", 100.)?;
    if read("gradientFill/reverse", 0.)? == 1. {
        stops.reverse();
        for (at, _) in &mut stops {
            *at = 1. - *at;
        }
    }
    if !(1.0..=1000.).contains(&scale) || !(0.0..=100.).contains(&opacity) {
        return Err("style_ramp_range");
    }
    Ok((stops, [angle, scale, opacity, mode, x, y, kind]))
}
// Static local drop shadows only. Layer-style angles describe the light,
// while the graphic layer stores the direction of the cast shadow.
fn local_shadow(g: craft_aep::PropGroup<'_, '_>) -> Option<super::Shadow> {
    use craft_aep::PropNode::Property;
    let values = |key| match g.get(key)? {
        Property(p) if !p.is_animated() && p.expression_enabled() != Some(true) => p.static_value(),
        _ => None,
    };
    let scalar = |key| match values(key)?.as_slice() {
        [n] if n.is_finite() => Some(*n),
        _ => None,
    };
    if scalar("dropShadow/useGlobalAngle")? != 0. || scalar("dropShadow/chokeMatte")? != 0. || !matches!(scalar("dropShadow/mode2")?, 1. | 5.) {
        return None;
    }
    let raw = values("dropShadow/color")?;
    let [_, r, g, b] = raw.as_slice() else {
        return None;
    };
    let color = [(*r / 255.) as f32, (*g / 255.) as f32, (*b / 255.) as f32, 1.];
    let opacity = scalar("dropShadow/opacity")?;
    let direction = (270. - scalar("dropShadow/localLightingAngle")?).rem_euclid(360.);
    let distance = scalar("dropShadow/distance")?;
    let softness = scalar("dropShadow/blur")?;
    if !color.iter().all(|x| (0.0..=1.).contains(x))
        || !(0.0..=100.).contains(&opacity)
        || !(0.0..=1000.).contains(&distance)
        || !(0.0..=1000.).contains(&softness)
    {
        return None;
    }
    Some(super::Shadow { color, opacity, direction, distance, softness, only: false, motion: Default::default() })
}
fn style_tags(ctx: &Context<'_, '_, '_>, owner: craft_aep::Layer<'_, '_>, items: &mut [Layer]) {
    use craft_aep::PropNode::{Group, Property};
    let Some(root) = owner.properties() else { return };
    let mut tags = std::collections::BTreeSet::new();
    if let Some(Group(text)) = root.get("ADBE Text Properties")
        && let Some(Group(animators)) = text.get("ADBE Text Animators")
    {
        for a in animators.entries().into_iter().take(32) {
            let Group(group) = a.node else { continue };
            let Some(Group(properties)) = group.get("ADBE Text Animator Properties") else { continue };
            for p in properties.entries().into_iter().take(32) {
                tags.insert(match p.match_name.as_str() {
                    "ADBE Text Fill Color" => match p.node {
                        Property(v) if v.expression_enabled() == Some(true) => "animator_fill_formula",
                        Property(v) if v.is_animated() => "animator_fill_keys",
                        _ => "animator_fill",
                    },
                    "ADBE Text Fill Hue" | "ADBE Text Fill Saturation" | "ADBE Text Fill Brightness" => "animator_fill_hsb",
                    "ADBE Text Stroke Color" => "animator_stroke",
                    _ => "animator_other",
                });
            }
        }
        if tags.contains("animator_fill_formula") {
            tags.insert(match animator_color(ctx, animators, items) {
                Ok(()) => "animator_fill_estimated",
                Err(tag) => tag,
            });
        }
    }
    for item in items.iter_mut() {
        item.literal.fx_channels.extend(&tags);
    }
    tags.clear();
    let Some(Group(styles)) = root.get("ADBE Layer Styles") else { return };
    for entry in styles.entries().into_iter().take(32) {
        let tag = match entry.match_name.trim_end_matches("/enabled") {
            "solidFill" => {
                overlay_tags(entry.match_name == "solidFill/enabled", entry.node, &mut tags);
                if styles.flags() == Some(1)
                    && entry.match_name == "solidFill/enabled"
                    && let Group(g) = entry.node
                    && g.flags() == Some(1)
                {
                    for item in items.iter_mut() {
                        if !item.literal.fx_channels.contains("vector_plate") {
                            item.literal.fx_channels.insert(if item.composition != ctx.id {
                                "overlay_group_target"
                            } else if matches!(item.content, Content::Text { .. }) {
                                "overlay_text_target"
                            } else {
                                "overlay_other_target"
                            });
                            continue;
                        }
                        if item.composition != ctx.id || owner.header().is_none_or(|o| o.id != item.id) {
                            item.literal.fx_channels.insert("shape_parent_overlay");
                            continue;
                        }
                        match shape_overlay(ctx, g) {
                            Ok(((color, source), mode)) => {
                                item.literal.vector_overlay = Some((color, mode));
                                item.literal.overlay_source = source;
                                if source.is_some() {
                                    item.literal.fx_channels.insert("overlay_direct_link");
                                }
                                item.literal.fx_channels.insert("shape_overlay_projected");
                            }
                            Err(tag) => {
                                item.literal.fx_channels.insert(tag);
                            }
                        }
                    }
                }
                "style_color_overlay"
            }
            "gradientFill" => {
                if let Group(g) = entry.node {
                    if styles.flags() == Some(1) && entry.match_name == "gradientFill/enabled" && g.flags() == Some(1) {
                        tags.insert("style_ramp_active");
                        for item in items.iter_mut() {
                            item.literal.fx_channels.insert(if item.composition != ctx.id || owner.header().is_none_or(|o| o.id != item.id) {
                                "style_ramp_parent"
                            } else if matches!(item.content, Content::Text { .. }) {
                                match text_ramp(g) {
                                    Ok(r) => {
                                        item.literal.style_ramp = Some(r);
                                        tags.insert("style_ramp_applied");
                                    }
                                    Err(tag) => {
                                        tags.insert(tag);
                                    }
                                }
                                "style_ramp_text"
                            } else {
                                "style_ramp_shape"
                            });
                        }
                    } else {
                        tags.insert("style_ramp_inactive");
                    }
                    for e in g.entries().into_iter().take(32) {
                        tags.insert(match e.match_name.as_str() {
                            "gradientFill/gradient" => "overlay_gradient_record",
                            "gradientFill/enabled" => "overlay_gradient_switch",
                            "gradientFill/opacity" => "overlay_gradient_opacity",
                            "gradientFill/angle" => "overlay_gradient_angle",
                            _ => "overlay_gradient_other",
                        });
                    }
                }
                "style_gradient_overlay"
            }
            "dropShadow" => {
                if styles.flags() == Some(1)
                    && entry.match_name == "dropShadow/enabled"
                    && let Group(group) = entry.node
                    && group.flags() == Some(1)
                    && let [item] = items
                    && item.composition == ctx.id
                    && let Content::Text { shadow, .. } = &mut item.content
                    && shadow.is_none()
                    && let Some(s) = local_shadow(group)
                {
                    *shadow = Some(s);
                    tags.insert("style_shadow_projected");
                }
                "style_shadow"
            }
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

// Report only known operation classes. Never emit private names, parameter
// labels, expression strings or externally supplied diagnostic keys.
fn formula_stage(name: &str) -> &'static str {
    match name {
        "ADBE Ramp" => "formula_stage_ramp",
        "ADBE Radial Shadow" => "formula_radial_shadow",
        "ADBE Drop Shadow2" | "ADBE Drop Shadow 2" => "formula_drop_shadow_v2",
        "ADBE ShadowHighlight" | "ADBE Shadow Highlight" | "ADBE Shadow/Highlight" => "formula_shadow_highlight",
        "ADBE Perspective Shadow" => "formula_perspective_shadow",
        "ADBE 4ColorGradient" | "ADBE Four Color Gradient" => "formula_stage_four_color",
        "ADBE Tritone" => "formula_stage_tritone",
        "ADBE Solid Composite" => "formula_stage_solid",
        "ADBE Stroke" | "ADBE Vegas" | "ADBE Write-on" => "formula_stage_stroke",
        "ADBE Beam" | "ADBE Laser" => "formula_stage_beam",
        "ADBE Lens Flare" | "ADBE Advanced Lightning" | "ADBE Lightning" => "formula_stage_lighting",
        "ADBE Change To Color" | "ADBE Change Color" | "ADBE Colorama" => "formula_stage_remap",
        "CC Light Sweep" | "CC Light Rays" | "CC Light Burst 2.5" | "CC Spotlight" => "formula_stage_cc_light",
        "CC Toner" | "CC Color Offset" | "CC Color Neutralizer" => "formula_stage_cc_color",
        "ADBE Easy Levels2" | "ADBE Easy Levels" | "ADBE Pro Levels2" => "formula_stage_levels",
        "ADBE Linear Color Key" | "ADBE Color Key" => "formula_stage_key",
        "ADBE Grid" => "formula_stage_grid",
        "ADBE Checkerboard" => "formula_stage_checkerboard",
        "ADBE Radio Waves" => "formula_stage_waves",
        "ADBE Color Balance 2" | "ADBE HUE SATURATION" => "formula_stage_balance",
        "ADBE Fractal Noise" | "ADBE Turbulent Noise" => "formula_stage_noise",
        "ADBE Geometry2" | "ADBE Geometry" => "formula_stage_geometry",
        "ADBE Shift Channels" | "ADBE Channel Combiner" | "ADBE Set Channels" => "formula_stage_channels",
        _ if name.starts_with("ADBE ") => {
            let token = name.to_ascii_lowercase();
            for (word, category) in [
                ("shadow", "shadow_family"),
                ("glo", "glow_family"),
                ("light", "light_family"),
                ("color", "color_family"),
                ("fill", "fill_family"),
                ("grad", "gradient_family"),
                ("tint", "tint_family"),
                ("ramp", "ramp_family"),
                ("style", "style_family"),
                ("generat", "generator_family"),
                ("key", "key_family"),
                ("noise", "noise_family"),
                ("tone", "tone_family"),
                ("blur", "blur_family"),
                ("stroke", "stroke_family"),
                ("lens", "lens_family"),
                ("flare", "flare_family"),
                ("balance", "balance_family"),
                ("channel", "channel_family"),
                ("composite", "composite_family"),
            ] {
                if token.contains(word) {
                    return category;
                }
            }
            "formula_stage_other_builtin"
        }
        _ if name.starts_with("CC ") => "formula_stage_other_cc",
        _ => "formula_stage_other_plugin",
    }
}

#[test]
fn diagnostic_classes_never_echo_unknown_effects() {
    assert_eq!(formula_stage("ADBE Ramp"), "formula_stage_ramp");
    assert_eq!(formula_stage("CC Light Sweep"), "formula_stage_cc_light");
    assert_eq!(formula_stage("ADBE Unlisted"), "formula_stage_other_builtin");
    assert_eq!(formula_stage("Unknown effect"), "formula_stage_other_plugin");
}

fn shadow_divisor(tail: &str) -> Option<f64> {
    let rhs = tail.trim_ascii().strip_prefix('/')?.trim_ascii();
    let n = literal::decimal(rhs.strip_prefix('(').and_then(|s| s.strip_suffix(')')).unwrap_or(rhs).as_bytes())?;
    (0.0001..=100000.).contains(&n).then_some(n)
}
#[test]
fn shadow_color_division_requires_a_positive_constant() {
    assert_eq!(shadow_divisor(" / 2.5"), Some(2.5));
    for tail in ["/ 0", "/-1", "/foo", "/2;foo", " + 3"] {
        assert_eq!(shadow_divisor(tail), None);
    }
}
fn shadow_percent(value: f64, max: Option<f64>) -> Option<f64> {
    let max = max?;
    (matches!(max, 1. | 100. | 255.) && (0.0..=max).contains(&value)).then_some(100. * value / max)
}
#[test]
fn radial_opacity_respects_declared_units() {
    assert_eq!(shadow_percent(127.5, Some(255.)), Some(50.));
    assert_eq!(shadow_percent(0.5, Some(1.)), Some(50.));
    assert_eq!(shadow_percent(50., Some(100.)), Some(50.));
    assert_eq!(shadow_percent(101., Some(100.)), None);
    assert_eq!(shadow_percent(1., None), None);
}

fn trace_shadow(fields: &[EffectParam<'_, '_>], tags: &mut std::collections::BTreeSet<&'static str>) {
    for f in fields.iter().take(32) {
        let key = f.name.to_ascii_lowercase();
        if f.kind == ParamKind::Checkbox {
            tags.insert(match f.value() {
                Some(V::Bool(true)) => "shadow_switch_on",
                Some(V::Bool(false)) => "shadow_switch_off",
                _ => "shadow_switch_unknown",
            });
        }
        if key == "color influence" {
            tags.insert(match f.valid_max() {
                Some(255.) => "shadow_influence_255",
                Some(100.) => "shadow_influence_percent",
                Some(1.) => "shadow_influence_unit",
                _ => "shadow_influence_other",
            });
        }
        if key == "projection distance" {
            tags.insert(match f.valid_max() {
                Some(100.) => "shadow_projection_percent",
                Some(1.) => "shadow_projection_unit",
                _ => "shadow_projection_other",
            });
        }
        if key == "render" {
            tags.insert(match f.kind {
                ParamKind::Popup => "shadow_render_popup",
                ParamKind::Checkbox => "shadow_render_checkbox",
                _ => "shadow_render_other_kind",
            });
            tags.insert(match f.popup_selected_item().map(str::to_ascii_lowercase).as_deref() {
                Some("regular") => "shadow_render_regular",
                Some("shadow only") => "shadow_render_only",
                Some("normal") => "shadow_render_normal",
                Some("glass edges") => "shadow_render_glass",
                Some(_) => "shadow_render_other",
                None => "shadow_render_missing",
            });
        }
        if key == "opacity" || key == "shadow opacity" {
            tags.insert(match f.valid_max() {
                Some(255.) => "shadow_pct_255",
                Some(1.) => "shadow_pct_unit",
                Some(100.) => "shadow_pct_percent",
                _ => "shadow_pct_other",
            });
        }
        if expression(f) {
            tags.insert(match f.kind {
                ParamKind::Point => "shadow_point_formula",
                ParamKind::Color => "shadow_paint_formula",
                ParamKind::Popup => "shadow_menu_formula",
                ParamKind::Checkbox => "shadow_check_formula",
                _ => "shadow_other_formula",
            });
        }
        if f.kind == ParamKind::Color
            && let Some(s) = f.stored().and_then(|p| p.expression())
        {
            for (token, tag) in [
                ("animator(", "shadow_animator"),
                (".property.", "shadow_property"),
                ("sourceText", "shadow_source_text"),
                ("fillColor", "shadow_fill_color"),
                ("strokeColor", "shadow_stroke_color"),
            ] {
                if s.contains(token) {
                    tags.insert(tag);
                }
            }
        }
        tags.insert(match key.as_str() {
            "shadow color" | "color" => "shadow_has_color",
            "shadow opacity" | "opacity" => "shadow_has_opacity",
            "light source" | "light position" => "shadow_has_source",
            "angle" | "direction" => "shadow_has_angle",
            "softness" | "blur" => "shadow_has_blur",
            "shadow distance" | "distance" => "shadow_has_distance",
            "shadow only" => "shadow_has_only",
            "render" => "shadow_has_render",
            "shadow type" | "type" => "shadow_has_type",
            "projection distance" => "shadow_has_projection",
            "color influence" => "shadow_has_influence",
            "color strength" => "shadow_has_strength",
            "transparency" => "shadow_has_transparency",
            "glass edges" => "shadow_has_glass",
            "render shadow only" => "shadow_render_switch",
            _ if f.index > 0 && matches!(f.kind, ParamKind::FloatSlider | ParamKind::IntSlider | ParamKind::FixedSlider) => "shadow_other_slider",
            _ if f.index > 0 && f.kind == ParamKind::Checkbox => "shadow_other_switch",
            _ => continue,
        });
        if let Some(body) = f.stored().filter(|_| expression(f)).and_then(|p| p.expression()).filter(|s| s.len() <= 4096) {
            let terms = if f.kind == ParamKind::Color {
                &[
                    ("layerStyle", "shadow_rgb_style"),
                    ("dropShadow", "shadow_rgb_drop"),
                    ("solidFill", "shadow_rgb_overlay"),
                    ("text.", "shadow_rgb_text"),
                    ("effect", "shadow_rgb_effect"),
                    ("value", "shadow_rgb_base"),
                    ("thisComp", "shadow_rgb_comp"),
                    ("comp(", "shadow_rgb_foreign"),
                    ("thisLayer", "shadow_rgb_local"),
                    ("parent", "shadow_rgb_parent"),
                    ("sampleImage", "shadow_rgb_sample"),
                    ("hexToRgb", "shadow_rgb_hex"),
                    ("color", "shadow_rgb_color"),
                    ("Color", "shadow_rgb_color"),
                    ("transform", "shadow_rgb_transform"),
                ][..]
            } else {
                &[
                    ("layerStyle", "shadow_knob_style"),
                    ("effect", "shadow_knob_effect"),
                    ("value", "shadow_knob_base"),
                    ("scale", "shadow_knob_scale"),
                    ("time", "shadow_knob_time"),
                ][..]
            };
            for &(token, tag) in terms {
                if body.contains(token) {
                    tags.insert(tag);
                }
            }
        }
    }
}

fn unresolved_color(p: &Project<'_, '_>, fx: &craft_aep::Effect<'_, '_>) -> Option<&'static str> {
    if matches!(fx.match_name(), "ADBE Fill" | "ADBE Tint" | "ADBE Color Control" | "ADBE Drop Shadow" | "ADBE Glo2" | "ADBE Glow") {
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
    fn radial_paint(&self, color: &EffectParam<'_, '_>, item: &mut Layer) -> Result<Paint, &'static str> {
        let mut paint = self.paint(color);
        if paint.is_err()
            && let Some(body) = color.stored().and_then(|p| p.expression()).and_then(|s| controllers::clean_color_expression(&s))
            && let Some((name, rest)) = body.split_once(").property.fillColor")
            && let Some((name, false)) = animator_selector(&format!("{name}).property.fillColor"))
        {
            let divisor = shadow_divisor(rest).ok_or("radial_divisor_unsupported")?;
            if let Some(craft_aep::PropNode::Group(a)) =
                self.owner.properties().and_then(|root| root.find(&["ADBE Text Properties", "ADBE Text Animators"]))
            {
                let entries = a.entries();
                if let [entry] = entries.as_slice()
                    && let craft_aep::PropNode::Group(g) = entry.node
                    && g.user_name().is_none_or(|s| s == name)
                    && let Some(craft_aep::PropNode::Property(p)) = g.find(&["ADBE Text Animator Properties", "ADBE Text Fill Color"])
                    && !p.is_animated()
                    && p.expression_enabled() == Some(true)
                    && let Some(src) = p.expression().filter(|s| s.len() <= 4096)
                    && let Ok(ink) = self.formula_color(&src)
                {
                    paint = Ok(ink);
                    item.literal.radial_divisor = Some(divisor);
                    item.literal.fx_channels.insert("radial_division_projected");
                }
            }
        }
        paint
    }
    fn radial(&self, items: &mut [Layer], fields: &[EffectParam<'_, '_>], h: &CompHeader) -> Result<(), &'static str> {
        let [item] = items else { return Err("radial_target") };
        if item.composition != self.id || !matches!(item.content, Content::Text { .. }) || self.owner.header().is_none_or(|v| v.id != item.id) {
            return Err("radial_scope");
        }
        if fields.len() > 32 || fields.iter().any(|f| f.is_animated()) {
            return Err("radial_keys");
        }
        let field = |name: &str| {
            let mut matches = fields.iter().filter(|f| f.name.eq_ignore_ascii_case(name));
            let f = matches.next()?;
            matches.next().is_none().then_some(f)
        };
        let color = field("Shadow Color").or_else(|| field("Color")).filter(|f| f.kind == ParamKind::Color).ok_or("radial_color_field")?;
        let paint = self.radial_paint(color, item);
        let light = field("Light Source")
            .filter(|f| f.kind == ParamKind::Point && !expression(f))
            .ok_or("radial_light")?
            .point_px(f64::from(h.width), f64::from(h.height))
            .ok_or("radial_point")?;
        if !light.iter().all(|v| v.abs() <= 100_000.) {
            return Err("radial_extent");
        }
        let opacity = field("Opacity").or_else(|| field("Shadow Opacity")).ok_or("radial_alpha")?;
        let value = self.constant_slider(opacity).ok_or("radial_opacity")?;
        let percent = shadow_percent(value, opacity.valid_max()).ok_or("radial_units")?;
        let softness = field("Softness").and_then(|f| self.constant_slider(f)).filter(|v| (0.0..=1000.).contains(v)).ok_or("radial_softness")?;
        let projection = field("Projection Distance").ok_or("radial_projection_field")?;
        let distance = self.constant_slider(projection).filter(|n| (0.0..=10000.).contains(n)).ok_or("radial_projection")?;
        let influence = field("Color Influence").ok_or("radial_influence_field")?;
        let v = self.constant_slider(influence).ok_or("radial_influence")?;
        let strength = if v == 0. {
            0.
        } else if let Some(pct) = shadow_percent(v, influence.valid_max()) {
            pct / 100.
        } else if let Some(max) = influence.valid_max().filter(|n| *n > 0. && v >= 0. && v <= *n) {
            item.literal.fx_channels.insert("radial_normalized");
            v / max
        } else {
            return Err("radial_influence_units");
        };
        let render = field("Render").filter(|v| !expression(v)).ok_or("radial_render")?;
        let only = match render.popup_selected_item().map(str::to_ascii_lowercase).as_deref() {
            Some("regular" | "normal") => false,
            Some("shadow only") => true,
            None if render.kind == ParamKind::Popup && render.popup_selected_index().is_none_or(|v| v == 1) => {
                item.literal.fx_channels.insert("radial_render_estimated");
                false
            }
            _ => return Err("radial_mode"),
        };
        if fields.iter().any(|f| f.kind == ParamKind::Checkbox && (expression(f) || !matches!(f.value(), Some(V::Bool(false))))) {
            return Err("radial_switch");
        }
        let (rgba, source) = paint?;
        item.literal.radial_shadow = Some((rgba, light, percent, softness, only, distance, strength));
        item.literal.shadow_source = source;
        Ok(())
    }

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
        let (color, source) = self.paint(field(1)?).map_err(|_| "shadow_color")?;
        let read = |f: &EffectParam<'_, '_>| {
            if f.kind != ParamKind::Angle {
                return self.constant_slider(f);
            }
            if !expression(f) {
                return number(f);
            }
            if f.is_animated() {
                return None;
            }
            let h = self.comps.get(&self.id)?.header()?;
            let (v, _) = controllers::glow_scalar(self.p, self.owner, &h, f).ok()?;
            v.is_finite().then_some(v)
        };
        let opacity = read(field(2)?).ok_or("shadow_opacity")? * 100. / 255.;
        let direction = read(field(3)?).ok_or("shadow_angle")?;
        let distance = read(field(4)?).ok_or("shadow_distance")?;
        let softness = read(field(5)?).ok_or("shadow_blur")?;
        let only = field(6)?;
        if expression(only) {
            return Err("shadow_switch");
        }
        let Some(V::Bool(only)) = only.value() else { return Err("shadow_switch") };
        if !(0.0..=100.).contains(&opacity) || direction.abs() > 360. || !(0.0..=1000.).contains(&distance) || !(0.0..=1000.).contains(&softness) {
            return Err("shadow_range");
        }
        let Content::Text { shadow, .. } = &mut item.content else { return Err("shadow_input") };
        item.literal.shadow_source = source;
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
    style_tags(&Context { p, owner, comps, slot: 0, id }, owner, items);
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
        if items.iter().any(|item| item.composition != id) {
            let tag = match fx.match_name() {
                "ADBE Fill" => "ancestor_fill",
                "ADBE Tint" => "ancestor_tint",
                "ADBE Ramp" => "ancestor_ramp",
                "ADBE Glo2" | "ADBE Glow" => "ancestor_glow",
                "ADBE Color Control" => "ancestor_color_control",
                name => category(name).unwrap_or("ancestor_other_effect"),
            };
            for item in items.iter_mut().filter(|item| item.composition != id) {
                item.literal.fx_channels.insert(tag);
            }
        }
        // Re-evaluate the generator paint after the complete composition
        // index is available. The initial scan only knows direct links.
        if fx.match_name() == "ADBE Grid" {
            let ctx = Context { p, owner, comps, slot, id };
            for item in items.iter_mut().filter(|l| l.composition == id && owner.header().is_some_and(|h| h.id == l.id)) {
                let (Some(grid), Content::Rectangle { size, .. }) = (&mut item.literal.grid, &item.content) else { continue };
                let mut resolved = false;
                let paint = std::cell::Cell::new(false);
                if let Ok(g) = craft_aep::project_grid(p, fx, *size, |f| {
                    let color = ctx.paint(f).ok()?.0;
                    paint.set(true);
                    Some(color)
                }) && paint.get()
                {
                    *grid = g;
                    resolved = true;
                }
                if resolved {
                    item.literal.fx_channels.insert("grid_formula_projected");
                }
            }
        }
        if fx.match_name() == "ADBE Radial Shadow" {
            let ctx = Context { p, owner, comps, slot, id };
            match ctx.radial(items, &p.effect_params(fx), _h) {
                Ok(()) => {
                    for item in items.iter_mut() {
                        item.literal.fx_channels.insert("radial_shadow_projected");
                        if item.literal.shadow_source.is_some() {
                            item.literal.fx_channels.insert("radial_shadow_link");
                        }
                    }
                    continue;
                }
                Err(tag) => {
                    for item in items.iter_mut() {
                        item.literal.fx_channels.insert(tag);
                    }
                }
            }
        }
        let color_issue = unresolved_color(p, fx);
        let generic_issue = color_issue.filter(|_| fx.match_name() != "ADBE Tritone");
        let mut stages = std::collections::BTreeSet::new();
        if generic_issue == Some("unresolved_color_formula") && !items.is_empty() {
            let ctx = Context { p, owner, comps, slot, id };
            let stage = formula_stage(fx.match_name());
            stages.insert(stage);
            let fields = p.effect_params(fx);
            if stage.contains("shadow") {
                trace_shadow(&fields, &mut stages);
            }
            for field in fields.iter().filter(|f| f.kind == ParamKind::Color && expression(f)).take(4) {
                stages.insert(match ctx.paint(field) {
                    Ok((_, Some(_))) => "formula_stage_linked",
                    Ok((_, None)) => "formula_stage_derived",
                    Err(tag) => tag,
                });
            }
            if fields.iter().any(|f| f.kind != ParamKind::Color && f.is_animated()) {
                stages.insert("formula_stage_keys");
            }
            if fields.iter().any(|f| f.kind != ParamKind::Color && expression(f)) {
                stages.insert("formula_stage_driven");
            }
        }
        for tag in [category(fx.match_name()), generic_issue].into_iter().flatten() {
            for item in items.iter_mut() {
                if fx.match_name() == "ADBE Grid" && tag == "unresolved_color_formula" && item.literal.fx_channels.contains("grid_formula_projected")
                {
                    continue;
                }
                // The dedicated solid path reports its own exact outcome. Do
                // not mark a successfully evaluated HSL ramp unresolved.
                if fx.match_name() == "ADBE Ramp"
                    && tag.starts_with("unresolved_color_")
                    && matches!(item.content, Content::Rectangle { .. })
                    && item.composition == id
                    && owner.header().is_some_and(|h| h.id == item.id && h.layer_type == craft_aep::LayerType::Av)
                {
                    continue;
                }
                if tag == "unresolved_color_formula" {
                    item.literal.fx_channels.extend(&stages);
                    item.literal.fx_channels.insert(match &item.content {
                        Content::Text { .. } => "formula_stage_text",
                        Content::Rectangle { .. } if item.literal.fx_channels.contains("vector_plate") => "formula_stage_vector",
                        Content::Rectangle { .. } => "formula_stage_rectangle",
                    });
                }
                item.literal.fx_channels.insert(tag);
            }
        }
        if matches!(fx.match_name(), "ADBE Glo2" | "ADBE Glow") {
            let ctx = Context { p, owner, comps, slot, id };
            glow::project(&ctx, &p.effect_params(fx), items, _h);
            continue;
        }
        if fx.match_name() == "ADBE Ramp" {
            for item in items.iter_mut() {
                let Content::Rectangle { size, fill, .. } = &item.content else { continue };
                if item.composition != id || owner.header().is_none_or(|h| h.id != item.id || h.layer_type != craft_aep::LayerType::Av) {
                    continue;
                }
                let ctx = Context { p, owner, comps, slot, id };
                let ramp = if effects.iter().enumerate().any(|(i, fx)| {
                    i != slot
                        && fx.enabled() != Some(false)
                        && !matches!(
                            fx.match_name(),
                            "ADBE Color Control" | "ADBE Slider Control" | "ADBE Checkbox Control" | "ADBE Point Control" | "ADBE Angle Control"
                        )
                }) {
                    Err("solid_ramp_stack")
                } else {
                    let fields = p.effect_params(fx);
                    let ramp = ctx.ramp(&fields, *size, *fill, &mut item.literal.fx_channels);
                    if ramp.is_err() {
                        for f in fields.iter().filter(|f| f.kind == ParamKind::Color).take(2) {
                            if let Err(tag) = ctx.paint(f) {
                                item.literal.fx_channels.insert("solid_ramp_color");
                                item.literal.fx_channels.insert(tag);
                                if let Some(s) = f.stored().and_then(|v| v.expression()).filter(|s| s.len() <= 4096) {
                                    for (token, kind) in [
                                        ("effect(", "color_effect_path"),
                                        ("if", "color_if"),
                                        ("?", "color_choice"),
                                        ("value", "color_value_ref"),
                                        ("linear(", "color_linear"),
                                        ("rgbToHsl(", "color_rgb_to_hsl"),
                                        (";", "color_statement"),
                                        ("*=", "color_scale_assign"),
                                        ("]", "color_index"),
                                        ("var ", "color_declared"),
                                        ("Math.", "color_math"),
                                        ("[0]", "color_hue"),
                                        ("[1]", "color_sat"),
                                        ("[2]", "color_light"),
                                        ("[3]", "color_alpha"),
                                        (",", "color_list"),
                                        ("hslToRgb(", "color_hsl"),
                                        ("*", "color_mul"),
                                        ("+", "color_add"),
                                        ("-", "color_sub"),
                                        ("=", "color_assign"),
                                        ("[", "color_array"),
                                        ("content(", "color_content"),
                                    ] {
                                        if s.contains(token) {
                                            item.literal.fx_channels.insert(kind);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    ramp
                };
                match ramp {
                    Ok(Ramp::Radial(a, b, center, radius)) => {
                        item.literal.radial = Some((a.0, b.0, center, radius));
                        item.literal.ramp_sources = [a.1, b.1];
                        item.literal.skipped_effects = false;
                        item.literal.fx_channels.insert("solid_radial_ramp");
                    }
                    Ok(Ramp::Linear(a, b, angle, offset)) => {
                        item.literal.ramp = Some((a.0, b.0, angle, offset));
                        item.literal.ramp_sources = [a.1, b.1];
                        item.literal.skipped_effects = false;
                        item.literal.fx_channels.insert("solid_linear_ramp");
                    }
                    Err(tag) => {
                        item.literal.fx_channels.insert(tag);
                        item.literal.skipped_animation = true;
                    }
                }
            }
            continue;
        }
        if fx.match_name() == "ADBE Tritone" {
            let ctx = Context { p, owner, comps, slot, id };
            let filter = ctx.tritone(&p.effect_params(fx));
            for item in items.iter_mut() {
                let direct = item.composition == id && owner.header().is_some_and(|h| h.id == item.id);
                let tag = match (&filter, &mut item.content) {
                    (Err(reason), _) => *reason,
                    (Ok(f), Content::Rectangle { fill, stroke, .. }) if direct && item.literal.fx_channels.contains("vector_plate") => {
                        if let Filter::Tritone(a, b, c, w) = f {
                            let weights = [mid_weight(*fill) * w, mid_weight(*stroke) * w];
                            // Measure the source luma before replacing any RGB,
                            // including on the budget fallback without extra stops.
                            let gradient = item.literal.vector_gradient.as_mut().map(|g| f.map_stops(&mut g.3));
                            let fill_linked = gradient.as_ref().map_or(weights[0] > 0. && fill[3] > 0., |v| v.iter().any(|&x| x > 0.));
                            item.literal.midtone = b.1.filter(|_| fill_linked || weights[1] > 0. && stroke[3] > 0.).map(|src| (src, b.0, weights));
                            item.literal.gradient_weights = gradient.filter(|_| item.literal.midtone.is_some()).unwrap_or_default();
                            if item.literal.midtone.is_some() {
                                item.literal.fx_channels.insert("tritone_live_mid");
                                if !item.literal.gradient_weights.is_empty() && fill_linked {
                                    item.literal.fx_channels.insert("tritone_gradient_mid");
                                }
                            }
                            for (paint, label) in [(a, "tritone_dark_link"), (b, "tritone_mid_link"), (c, "tritone_light_link")] {
                                if paint.1.is_some_and(|src| (src.0, src.1, src.2) != (id, item.id, slot)) {
                                    item.literal.fx_channels.insert(label);
                                }
                                if paint.1.is_none() {
                                    item.literal.fx_channels.insert("tritone_derived");
                                }
                            }
                            if *w != 1. {
                                item.literal.fx_channels.insert("tritone_mixed");
                            }
                        }
                        (*fill, item.literal.fill_source) = f.apply((*fill, item.literal.fill_source));
                        if item.literal.fill_source.is_some() {
                            item.literal.fx_channels.insert("tritone_fill_endpoint");
                        }
                        (*stroke, item.literal.stroke_source) = f.apply((*stroke, item.literal.stroke_source));
                        if item.literal.stroke_source.is_some() && stroke[3] > 0. {
                            item.literal.fx_channels.insert("tritone_stroke_endpoint");
                        }
                        if color_issue == Some("unresolved_color_formula") {
                            item.literal.fx_channels.insert("tritone_formula_projected");
                        }
                        "tritone_preview"
                    }
                    _ => "tritone_composite",
                };
                // The generic scan sees expression syntax, not whether this
                // particular effect was rendered. Preserve failures from
                // other effects on the same layer.
                if tag != "tritone_preview"
                    && let Some(issue) = color_issue
                {
                    item.literal.fx_channels.insert(issue);
                }
                item.literal.fx_channels.insert(tag);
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
            } else if matches!(items, [Layer { content: Content::Text { shadow: None, .. }, .. }])
                && effects.iter().filter(|e| e.enabled() != Some(false) && e.match_name() == "ADBE Drop Shadow").count() == 1
                && fields.iter().any(|f| f.index == 6 && !expression(f) && matches!(f.value(), Some(V::Bool(false))))
            {
                // A partial preview can retain a single local drop shadow.
                // Filters after it may still change the combined result.
                match ctx.single_shadow(items, &fields) {
                    Ok(()) => "shadow_stack_projected",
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
                Content::Rectangle { fill, stroke, .. }
                    if item.literal.fx_channels.contains("vector_plate")
                        && item.literal.vector_gradient.is_none()
                        && ((item.composition == id && owner.header().is_some_and(|h| h.id == item.id))
                            || (item.composition != id
                                && item.literal.fx_channels.contains("vector_rect_preview")
                                && matches!(filter, Ok(Filter::Fill(_, 1.))))) =>
                {
                    if item.composition != id {
                        item.literal.fx_channels.insert("ancestor_fill_projected");
                    }
                    if let Ok(f) = &filter {
                        let alpha = stroke[3];
                        if alpha > 0. {
                            (*stroke, item.literal.stroke_source) = f.apply((*stroke, item.literal.stroke_source));
                            stroke[3] = alpha;
                        }
                    }
                    if fill[3] == 0. {
                        continue;
                    }
                    fill
                }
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
                        Filter::Tritone(..) => "tritone_preview",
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
    use super::{Filter, literal_color, mid_weight};
    #[test]
    fn tritone_preserves_midtones_on_rising_and_falling_gradient_segments() {
        let f = Filter::Tritone(([0., 0., 1., 1.], None), ([1.; 4], None), ([1., 0., 0., 1.], None), 0.5);
        let mut stops = vec![(0., [0.; 4]), (0.25, [1.; 4]), (1., [0.; 4])];
        assert_eq!(f.map_stops(&mut stops), [0., 0.5, 0., 0.5, 0.]);
        assert_eq!(stops.len(), 5);
        assert_eq!(stops[1], (0.125, [0.75, 0.75, 0.75, 0.5]));
        assert_eq!(stops[3], (0.625, stops[1].1));
        let mut dense = (0..63).map(|i| (i as f64 / 62., [(i % 2) as f32; 4])).collect();
        assert_eq!(f.map_stops(&mut dense), vec![0.; 63]);
        assert_eq!(dense.len(), 63);
        assert_eq!(dense[0].1, [0., 0., 0.5, 0.]);
    }

    #[test]
    fn gradient_midtone_delta_matches_reapplying_the_filter() {
        let source = Some((2, 3, 4, 5));
        let filter = |mid| Filter::Tritone(([0.; 4], None), (mid, source), ([1.; 4], None), 0.75);
        let old = [0.2, 0.5, 0.9, 1.];
        let new = [0.6, 0.3, 0.2, 1.];
        let mut initial = vec![(0., [0.1, 0.2, 0.3, 0.]), (0.75, [0.75; 4]), (1., [0.5; 4])];
        let mut edited = initial.clone();
        let weights = filter(old).map_stops(&mut initial);
        assert_eq!(weights, filter(new).map_stops(&mut edited));
        assert_eq!(weights.len(), 4);
        for (((p, before), (q, after)), weight) in initial.iter().zip(&edited).zip(weights) {
            assert_eq!(p, q);
            assert_eq!(before[3], after[3]);
            for i in 0..3 {
                assert!((before[i] + weight * (new[i] - old[i]) - after[i]).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn tritone_preserves_alpha_and_mixes_original() {
        assert_eq!(mid_weight([0.25; 4]), 0.5);
        assert_eq!(mid_weight([0.75; 4]), 0.5);
        let source = Some((1, 2, 3, 4));
        let palette = |w| Filter::Tritone(([0., 0., 1., 1.], None), ([1., 0., 0., 1.], source), ([1.; 4], None), w);
        assert_eq!(palette(1.).apply(([0.5; 4], None)).1, source);
        let f = palette(0.75);
        assert_eq!(f.apply(([0.5, 0.5, 0.5, 0.25], None)).0, [0.875, 0.125, 0.125, 0.25]);
        assert_eq!(f.apply(([0., 0., 0., 0.5], None)).0, [0., 0., 0.75, 0.5]);
        assert_eq!(f.apply(([1.; 4], None)).0, [1.; 4]);
    }
    #[test]
    fn literal_colors_reject_suffixes_and_preserve_transparency() {
        assert_eq!(literal_color(" [0, 1, 0.25]; "), Some([0., 1., 0.25, 1.]));
        assert_eq!(literal_color("[.125, 1, 0, .75]"), Some([0.125, 1., 0., 0.75]));
        for bad in ["[.,1,0]", "[.2e1,0,0]", "[.2*value,0,0]", "[1,0,0];x", "[1,2,0]", "[0,1]", "[1,0,0,0,0]"] {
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
