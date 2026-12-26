//! Uniform-text glow projection. Preserve the input fill independently of
//! the halo and never replace it with a template's glow endpoint.
use super::{Content, Context, EffectParam, Layer, Paint, ParamKind, expression, number};

fn field<'a, 'f, 'b>(fields: &'a [EffectParam<'f, 'b>], name: &str) -> Option<&'a EffectParam<'f, 'b>> {
    let mut matching = fields.iter().filter(|f| f.name.eq_ignore_ascii_case(name));
    let first = matching.next()?;
    matching.next().is_none().then_some(first)
}

fn normalized(n: f64, max: f64) -> Option<f64> {
    if !(0.0..=max).contains(&n) || !matches!(max, 1. | 100. | 255.) {
        return None;
    }
    Some(n / max)
}

// Only combine choices from a single accepted effect. Layer diagnostics may
// also include a second glow that was skipped or belonged to an ancestor.
fn mode_tags(operation: Option<&str>, original: Option<&str>, source: Option<&str>) -> impl Iterator<Item = &'static str> {
    let selected = |v: Option<&str>, label: &str| v.is_some_and(|s| s.eq_ignore_ascii_case(label));
    [
        (selected(operation, "Add") && selected(original, "Behind")).then_some("glow_add_over_source"),
        selected(source, "Alpha Channel").then_some("glow_use_alpha"),
    ]
    .into_iter()
    .flatten()
}

fn selected<'a>(fields: &'a [EffectParam<'_, '_>], name: &str) -> Option<&'a str> {
    let f = field(fields, name)?;
    if f.kind != ParamKind::Popup || f.is_animated() || expression(f) {
        return None;
    }
    f.popup_selected_item()
}

fn measured(ctx: &Context<'_, '_, '_>, h: &super::CompHeader, x: &EffectParam<'_, '_>) -> Option<f64> {
    if !expression(x) {
        return number(x);
    }
    super::controllers::glow_scalar(ctx.p, ctx.owner, h, x).ok().map(|(v, _)| v)
}
enum Colors {
    Unspecified,
    Original,
    Pair(Paint, Paint),
}
struct Settings {
    radius: f64,
    intensity: f64,
    threshold: f64,
    colors: Colors,
}
fn settings(h: &super::CompHeader, ctx: &Context<'_, '_, '_>, fields: &[EffectParam<'_, '_>]) -> Result<Settings, &'static str> {
    let radius = field(fields, "Glow Radius").ok_or("glow_radius_field")?;
    let intensity = field(fields, "Glow Intensity").ok_or("glow_intensity_field")?;
    let threshold = field(fields, "Glow Threshold").ok_or("glow_threshold_field")?;
    let colors = field(fields, "Glow Colors").ok_or("glow_colors_field")?;
    let read = |x: &EffectParam<'_, '_>| measured(ctx, h, x);
    if radius.is_animated() {
        return Err("glow_radius_keys");
    }
    let radius = read(radius)
        .or_else(|| match radius.recorded_value() {
            Some(craft_aep::ParamValue::Number(v)) if expression(radius) && v > 0. => Some(v),
            _ => None,
        })
        .filter(|n| (0.0..=1000.).contains(n))
        .ok_or(if expression(radius) { "glow_radius_formula" } else { "glow_radius" })?;
    let intensity = read(intensity).filter(|n| (0.0..=100.).contains(n)).ok_or("glow_intensity")?;
    let threshold =
        normalized(read(threshold).ok_or("glow_threshold")?, threshold.valid_max().ok_or("glow_threshold_range")?).ok_or("glow_threshold_units")?;
    if colors.is_animated() || expression(colors) {
        return Err("glow_colors_driven");
    }
    // A borrowed popup definition carries labels but has no authoritative
    // selection. Preserve the measured geometry separately from the mode.
    if colors.stored().is_none()
        && colors.popup_selected_index().is_none()
        && colors.items.as_ref().is_some_and(|items| items.iter().any(|s| s.eq_ignore_ascii_case("Original Colors")))
    {
        return Ok(Settings { radius, intensity, threshold, colors: Colors::Unspecified });
    }
    let mode = colors.popup_selected_item().ok_or(if colors.items.is_none() {
        "glow_menu_missing"
    } else if colors.popup_selected_index().is_none() {
        "glow_menu_index"
    } else {
        "glow_menu_choice"
    })?;
    let colors = if mode.eq_ignore_ascii_case("Original Colors") {
        Colors::Original
    } else if mode.eq_ignore_ascii_case("A & B Colors") || mode.eq_ignore_ascii_case("A and B Colors") {
        let a = ctx.paint(field(fields, "Color A").ok_or("glow_a_field")?)?;
        let b = ctx.paint(field(fields, "Color B").ok_or("glow_b_field")?)?;
        Colors::Pair(a, b)
    } else {
        return Err("glow_color_mode");
    };
    Ok(Settings { radius, intensity, threshold, colors })
}

pub(super) fn project(ctx: &Context<'_, '_, '_>, fields: &[EffectParam<'_, '_>], items: &mut [Layer], h: &super::CompHeader) {
    let settings = settings(h, ctx, fields);
    let mut tags = std::collections::BTreeSet::new();
    if let Some(f) = field(fields, "Glow Radius").filter(|f| expression(f))
        && let Some(s) = f.stored().and_then(|p| p.expression()).filter(|s| s.len() <= 4096)
    {
        match super::controllers::glow_scalar(ctx.p, ctx.owner, h, f) {
            Err(tag) => {
                if settings.is_ok() {
                    tags.insert("glow_stored_radius");
                }
                tags.insert(tag);
                if s.contains('[') {
                    tags.insert("glow_index");
                }
                if s.contains('/') {
                    tags.insert("glow_divide");
                }
                if s.matches("effect(").count() > 1 {
                    tags.insert("glow_multi_effect");
                }
                if s.contains("transform") {
                    tags.insert("glow_transform");
                }
            }
            Ok((_, own)) if settings.is_ok() => {
                tags.insert("glow_radius_snapshot");
                if own {
                    tags.insert("glow_self_input");
                }
            }
            _ => {}
        }
        for (token, kind) in [
            ("effect(", "glow_effect"),
            ("value", "glow_value"),
            ("*", "glow_mul"),
            ("=", "glow_assign"),
            ("time", "glow_time"),
            ("wiggle(", "glow_wiggle"),
            ("if", "glow_if"),
            ("linear(", "glow_linear"),
        ] {
            if s.contains(token) {
                tags.insert(kind);
            }
        }
    }
    for f in fields.iter().filter(|f| f.kind == ParamKind::Color) {
        if expression(f) {
            tags.insert(if ctx.paint(f).is_ok() { "glow_color_linked" } else { "glow_color_unresolved" });
        }
    }
    for f in fields.iter().filter(|f| f.kind == ParamKind::Popup) {
        if let Some(s) = f.popup_selected_item() {
            match s.to_ascii_lowercase().as_str() {
                "original colors" => {
                    tags.insert("glow_original");
                }
                "a & b colors" | "a and b colors" => {
                    tags.insert("glow_pair");
                }
                "alpha channel" => {
                    tags.insert("glow_alpha");
                }
                "color channels" => {
                    tags.insert("glow_rgb");
                }
                "on top" => {
                    tags.insert("glow_top");
                }
                "behind" => {
                    tags.insert("glow_behind");
                }
                "add" => {
                    tags.insert("glow_add");
                }
                _ => {}
            }
        }
    }
    for item in items {
        let Content::Text { fill, .. } = &item.content else {
            continue;
        };
        let info = &mut item.literal;
        info.fx_channels.extend(&tags);
        if info.glow.is_some() {
            info.fx_channels.insert("glow_stack");
            continue;
        }
        let settings = match &settings {
            Ok(s) => s,
            Err(tag) => {
                info.fx_channels.insert(tag);
                continue;
            }
        };
        apply(info, *fill, settings);
        info.fx_channels.extend(mode_tags(
            selected(fields, "Glow Operation"),
            selected(fields, "Composite Original"),
            selected(fields, "Glow Based On"),
        ));
    }
}

fn apply(info: &mut super::literal::Inspection, fill: super::Color, settings: &Settings) {
    let c = match settings.colors {
        Colors::Unspecified => {
            info.fx_channels.insert("glow_unknown_palette");
            fill
        }
        Colors::Original => {
            info.glow_sources[0] = info.fill_source;
            fill
        }
        Colors::Pair(a, b) => {
            info.glow_sources = [a.1, b.1];
            info.glow_end = Some(b.0);
            a.0
        }
    };
    info.glow = Some((c, settings.radius, settings.intensity, settings.threshold));
    info.fx_channels.insert("glow_approximate");
}

#[test]
fn glow_requires_matched_operation_and_composite_choices() {
    let tags = |a, b, c| mode_tags(a, b, c).collect::<Vec<_>>();
    assert_eq!(tags(Some("Add"), Some("Behind"), Some("Color Channels")), ["glow_add_over_source"]);
    assert_eq!(tags(Some("Add"), Some("On Top"), Some("Alpha Channel")), ["glow_use_alpha"]);
    assert!(tags(Some("Add"), None, None).is_empty());
    assert!(tags(Some("Normal"), Some("Behind"), None).is_empty());
}

#[test]
fn only_verified_glow_threshold_ranges() {
    assert_eq!(normalized(127.5, 255.), Some(0.5));
    assert_eq!(normalized(90., 100.), Some(0.9));
    assert_eq!(normalized(0.6, 1.), Some(0.6));
    assert_eq!(normalized(0.6, 2.), None);
    assert_eq!(normalized(f64::NAN, 1.), None);
}

#[test]
fn glow_keeps_fill_and_endpoint_controls_independent() {
    let fill = [1.; 4];
    let body = Some((7, 1, 2, 1));
    let a = ([1., 0., 0., 1.], Some((7, 1, 3, 1)));
    let b = ([0., 1., 0., 1.], Some((7, 1, 4, 1)));
    for (colors, first, end, sources) in [(Colors::Original, fill, None, [body, None]), (Colors::Pair(a, b), a.0, Some(b.0), [a.1, b.1])] {
        let mut info = super::literal::Inspection::default();
        info.fill_source = body;
        apply(&mut info, fill, &Settings { radius: 41., intensity: 2., threshold: 0.2, colors });
        assert_eq!(info.fill_source, body);
        assert_eq!(info.glow, Some((first, 41., 2., 0.2)));
        assert_eq!(info.glow_end, end);
        assert_eq!(info.glow_sources, sources);
    }
}
