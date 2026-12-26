//! Partial projection for text character offsets (Shift69, Range69 and Random69).
use super::{Layer, literal::Inspection};
use craft_aep::{CompHeader, PropGroup, PropNode};

type Curve = Vec<(i32, f64)>;
// offset, start/end, range offset, amount, seed, opacity, character range, smoothness
pub(super) type Animator = [Curve; 9];

impl Layer {
    /// Character offset, percentage range start/end, range offset, amount
    /// optional random seed, opacity, character range and selector smoothness.
    /// All tracks use the layer opacity clock.
    pub fn character_tracks(&self) -> &[[Vec<(i32, f64)>; 9]] {
        &self.literal.characters
    }
}

fn curve(g: PropGroup<'_, '_>, name: &str, default: f64, h: &CompHeader, delay: i32, scan: &mut Inspection) -> Option<Curve> {
    let prop = match g.get(name) {
        None => return Some(vec![(0, default)]),
        Some(PropNode::Property(prop)) => prop,
        _ => return None,
    };
    if prop.expression_enabled() == Some(true) {
        scan.fx_channels.insert("character_formula");
        return None;
    }
    let scalar = |v: &[f64]| v.first().copied().filter(|v| v.abs() <= 65535.);
    if !prop.is_animated() {
        return Some(vec![(0, scalar(&prop.static_value()?)?)]);
    }
    let rate = prop.time_scale()?;
    if rate == 0 {
        return None;
    }
    let mut track = if let Some(k) = super::curves::keys(prop, scalar) {
        k
    } else {
        let keys = prop.keys()?;
        if keys.len() > 256 {
            return None;
        }
        scan.fx_channels.insert("character_keys_linearized");
        let mut track = Vec::new();
        for key in keys.keyframes() {
            track.push((key.time_units()?, scalar(&key.value()?)?));
        }
        track
    };
    for (t, _) in &mut track {
        *t = i32::try_from(i64::from(*t) * i64::from(h.time_base.timescale) / i64::from(rate)).ok()?.checked_add(delay)?;
    }
    (!track.is_empty() && track.len() <= 512 && track.windows(2).all(|p| p[0].0 < p[1].0)).then_some(track)
}

fn read(g: PropGroup<'_, '_>, props: PropGroup<'_, '_>, h: &CompHeader, delay: i32, scan: &mut Inspection) -> Option<Animator> {
    use PropNode::{Group, Property};
    let Group(selectors) = g.get("ADBE Text Selectors")? else { return None };
    let entries = selectors.entries();
    let [s] = entries.as_slice() else { return None };
    if s.match_name != "ADBE Text Selector" {
        scan.fx_channels.insert("character_selector_custom");
        return None;
    }
    let Group(range) = s.node else { return None };
    let Group(adv) = range.get("ADBE Text Range Advanced")? else { return None };
    let fixed = |key, default| match adv.get(key) {
        None => Some(default),
        Some(Property(v)) if !v.is_animated() && v.expression_enabled() != Some(true) => v.static_value()?.first().copied(),
        _ => None,
    };
    if fixed("ADBE Text Range Units", 1.)? != 1. || fixed("ADBE Text Range Type2", 1.)? != 1. || fixed("ADBE Text Selector Mode", 1.)? != 1. {
        scan.fx_channels.insert("character_units");
        return None;
    }
    if fixed("ADBE Text Range Shape", 1.)? != 1. {
        scan.fx_channels.insert("character_non_square");
        return None;
    }
    let seed = if fixed("ADBE Text Randomize Order", 0.)? == 1. {
        scan.fx_channels.insert("character_random_estimate");
        curve(adv, "ADBE Text Random Seed", 0., h, delay, scan)?
    } else {
        vec![]
    };
    // Shift69's default range (1) leaves spaces unchanged. A nondefault
    // range requests unrestricted character substitution in partial mode.
    let mode = curve(props, "ADBE Text Character Range", 1., h, delay, scan)?;
    if mode.len() != 1 || !matches!(mode[0].1, 1. | 2.) {
        scan.fx_channels.insert("character_range_unknown");
        return None;
    }
    if mode[0].1 == 2. {
        scan.fx_channels.insert("character_codepoint_estimate");
    }
    let smooth = curve(adv, "ADBE Text Selector Smoothness", 100., h, delay, scan)?;
    if smooth.iter().any(|k| !(0.0..=100.).contains(&k.1)) {
        return None;
    }
    if smooth.iter().any(|k| k.1 != 100.) {
        scan.fx_channels.insert("character_smoothness");
    }
    Some([
        curve(props, "ADBE Text Character Offset", 0., h, delay, scan)?,
        curve(range, "ADBE Text Percent Start", 0., h, delay, scan)?,
        curve(range, "ADBE Text Percent End", 100., h, delay, scan)?,
        curve(range, "ADBE Text Percent Offset", 0., h, delay, scan)?,
        curve(adv, "ADBE Text Selector Max Amount", 100., h, delay, scan)?,
        seed,
        curve(props, "ADBE Text Opacity", 100., h, delay, scan)?,
        mode,
        smooth,
    ])
}

pub(super) fn project(source: craft_aep::Layer<'_, '_>, h: &CompHeader, delay: i32, scan: &mut Inspection) {
    use PropNode::Group;
    let Some(Group(animators)) = source.properties().and_then(|g| g.find(&["ADBE Text Properties", "ADBE Text Animators"])) else { return };
    for entry in animators.entries().into_iter().take(16) {
        let Group(g) = entry.node else { continue };
        if g.flags() != Some(1) {
            continue;
        }
        let Some(Group(props)) = g.get("ADBE Text Animator Properties") else { continue };
        for p in props.entries().into_iter().take(20) {
            scan.fx_channels.insert(match p.match_name.as_str() {
                "ADBE Text Character Offset" => "character_offset",
                "ADBE Text Character Range" => "character_range",
                "ADBE Text Character Change Type" => "character_alignment",
                "ADBE Text Character Replace" => "character_replace",
                "ADBE Text Position 3D" => "character_position",
                "ADBE Text Opacity" => "character_opacity",
                "ADBE Text Scale 3D" => "character_scale",
                "ADBE Text Blur" => "character_blur",
                "ADBE Text Tracking Amount" => "character_tracking",
                _ => "character_other",
            });
        }
        let shift = props.get("ADBE Text Character Offset").is_some();
        let opacity = props.get("ADBE Text Opacity").is_some();
        if (shift || opacity) && scan.characters.len() < 4 {
            if let Some(anim) = read(g, props, h, delay, scan) {
                scan.characters.push(anim);
                if shift {
                    scan.fx_channels.insert("character_offset_projected");
                }
                if opacity {
                    scan.fx_channels.insert("character_opacity_projected");
                }
            } else {
                scan.fx_channels.insert("character_unsupported");
            }
        }
    }
}

#[test]
fn original_offset_range_and_random_seed() {
    let Some(dir) = craft_testkit::corpus::pinned(Some("CRAFT_MOGRT_ANIMATOR"), include_str!("../../tests/it/animators.tsv")) else { return };
    for name in ["Shift", "Range", "Random", "OpacityRange"] {
        let bytes = std::fs::read(dir.join(format!("{name}69.aep"))).unwrap();
        let file = craft_aep::parse(&bytes).unwrap();
        let p = craft_aep::Project::new(&file).unwrap();
        let comp = p.all_items().into_iter().find_map(|i| i.comp()).unwrap();
        let h = comp.header().unwrap();
        let mut scan = Inspection::default();
        project(comp.layers().next().unwrap(), &h, 0, &mut scan);
        let t = &scan.characters[0];
        assert_eq!(t[7], [(0, 1.)]);
        assert_eq!(t[8], [(0, 100.)]);
        if name == "OpacityRange" {
            assert_eq!(t[6].first(), Some(&(0, 0.)));
            assert_eq!(t[6].last(), Some(&(h.time_base.timescale as i32, 100.)));
            continue;
        }
        assert_eq!(t[0].first(), Some(&(0, 5.)));
        assert_eq!(t[0].last(), Some(&(h.time_base.timescale as i32, 0.)));
        assert_eq!(t[1].last().unwrap().1, if name == "Shift" { 0. } else { 100. });
        assert_eq!(!t[5].is_empty(), name == "Random");
    }
}
