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

#[derive(Clone, Copy)]
struct Context<'p, 'f, 'a> {
    project: &'p craft_aep::Project<'f, 'a>,
    layer: craft_aep::Layer<'f, 'a>,
    h: &'p CompHeader,
    delay: i32,
}

fn curve<'f, 'a>(g: PropGroup<'f, 'a>, name: &str, default: f64, cx: Context<'_, 'f, 'a>, scan: &mut Inspection) -> Option<Curve> {
    let prop = match g.get(name) {
        None => return Some(vec![(0, default)]),
        Some(PropNode::Property(prop)) => prop,
        _ => return None,
    };
    let base = stored(prop, cx.h, cx.delay, scan);
    if prop.expression_enabled() != Some(true) {
        return base;
    }
    scan.fx_channels.insert("character_formula");
    let track = super::controllers::character_scalar(cx.project, cx.layer, cx.h, prop, base)?;
    scan.fx_channels.insert("character_formula_projected");
    Some(track)
}

// The general curve reader subdivides a cubic into 32 equal intervals.
// A tiny interpolation error at a frame boundary can select a different
// codepoint. Keep those samples for remapping and add exact frame samples.
fn frame_samples(prop: craft_aep::Property<'_, '_>, frame: u32, delay: i32, track: &mut Curve) -> Option<()> {
    use craft_aep::Interpolation as I;
    let step = i64::from(frame);
    if step == 0 {
        return None;
    }
    let keys = prop.keys()?.keyframes().collect::<Vec<_>>();
    let mut extra = Vec::new();
    for both in keys.windows(2) {
        let (a, b) = (both[0], both[1]);
        if a.interpolation_out()? == I::Hold || (a.interpolation_out()? != I::Bezier && b.interpolation_in()? != I::Bezier) {
            continue;
        }
        let (start, end) = (a.time_units()?, b.time_units()?);
        let seconds = (f64::from(end) - f64::from(start)) / f64::from(prop.time_scale()?);
        let ease = super::curves::ease(a, b, 0, seconds, *a.value()?.first()?, *b.value()?.first()?)?;
        for time in frame_times(start, end, step, delay)? {
            if track.binary_search_by_key(&time, |k| k.0).is_ok() {
                continue;
            }
            if track.len() + extra.len() >= 512 {
                return None;
            }
            let val = ease.at((f64::from(time) - f64::from(start)) / (f64::from(end) - f64::from(start)));
            if !val.is_finite() || val.abs() > 65535. {
                return None;
            }
            extra.push((time, val));
        }
    }
    if !extra.is_empty() {
        track.extend(extra);
        track.sort_unstable_by_key(|k| k.0);
    }
    Some(())
}
fn frame_times(start: i32, end: i32, step: i64, delay: i32) -> Option<impl Iterator<Item = i32>> {
    if end <= start || !(1..=i64::from(u32::MAX)).contains(&step) {
        return None;
    }
    let offset = i64::from(delay);
    let first = ((i64::from(start) + offset).div_euclid(step) + 1) * step - offset;
    Some((first..i64::from(end)).step_by(step as usize).map(|t| t as i32))
}
#[test]
fn selector_keys_sample_shifted_composition_frames_only() {
    let times = |delay| frame_times(3, 21, 5, delay).unwrap().collect::<Vec<_>>();
    assert_eq!(times(2), [8, 13, 18]);
    assert_eq!(times(-1), [6, 11, 16]);
    assert_eq!(times(-15), [5, 10, 15, 20]);
    assert!(frame_times(3, 8, 0, 1).is_none());
}

fn stored(prop: craft_aep::Property<'_, '_>, h: &CompHeader, delay: i32, scan: &mut Inspection) -> Option<Curve> {
    let scalar = |v: &[f64]| v.first().copied().filter(|v| v.abs() <= 65535.);
    if !prop.is_animated() {
        return Some(vec![(0, scalar(&prop.static_value()?)?)]);
    }
    let rate = prop.time_scale()?;
    if rate == 0 {
        return None;
    }
    let mut track = if let Some(mut k) = super::curves::keys(prop, scalar) {
        if rate == h.time_base.timescale && frame_samples(prop, h.time_base.frame_duration, delay, &mut k).is_none() {
            scan.fx_channels.insert("character_subframe_limit");
        }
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

fn read<'f, 'a>(g: PropGroup<'f, 'a>, props: PropGroup<'f, 'a>, cx: Context<'_, 'f, 'a>, scan: &mut Inspection) -> Option<Animator> {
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
        curve(adv, "ADBE Text Random Seed", 0., cx, scan)?
    } else {
        vec![]
    };
    // Shift69's default range (1) leaves spaces unchanged. A nondefault
    // range requests unrestricted character substitution in partial mode.
    let mode = curve(props, "ADBE Text Character Range", 1., cx, scan)?;
    if mode.len() != 1 || !matches!(mode[0].1, 1. | 2.) {
        scan.fx_channels.insert("character_range_unknown");
        return None;
    }
    if mode[0].1 == 2. {
        scan.fx_channels.insert("character_codepoint_estimate");
    }
    let smooth = curve(adv, "ADBE Text Selector Smoothness", 100., cx, scan)?;
    if smooth.iter().any(|k| !(0.0..=100.).contains(&k.1)) {
        return None;
    }
    if smooth.iter().any(|k| k.1 != 100.) {
        scan.fx_channels.insert("character_smoothness");
    }
    Some([
        curve(props, "ADBE Text Character Offset", 0., cx, scan)?,
        curve(range, "ADBE Text Percent Start", 0., cx, scan)?,
        curve(range, "ADBE Text Percent End", 100., cx, scan)?,
        curve(range, "ADBE Text Percent Offset", 0., cx, scan)?,
        curve(adv, "ADBE Text Selector Max Amount", 100., cx, scan)?,
        seed,
        curve(props, "ADBE Text Opacity", 100., cx, scan)?,
        mode,
        smooth,
    ])
}

pub(super) fn project<'f, 'a>(
    project: &craft_aep::Project<'f, 'a>,
    source: craft_aep::Layer<'f, 'a>,
    h: &CompHeader,
    delay: i32,
    scan: &mut Inspection,
) {
    let cx = Context { project, layer: source, h, delay };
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
            if let Some(anim) = read(g, props, cx, scan) {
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
        project(&p, comp.layers().next().unwrap(), &h, 0, &mut scan);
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
