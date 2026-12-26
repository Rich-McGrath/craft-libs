//! Spatial side of a partial projection. A mask stays in the AV source
//! canvas and the instance transform maps that canvas into its owner.
use super::{Layer, sampled::Motion};
use crate::composition::masks::{Mask, interpolate, mix};
use craft_aep::{CompHeader, EffectParam, ParamKind as K, ParamValue as V, Project};

type Track = Vec<(i32, [f64; 7])>;

/// Fast Box Blur2 parameters from the typed definitions (AEP 412–416).
#[derive(Clone, Debug, PartialEq)]
pub struct NestedBlur {
    /// Radius in source pixels at presentation ticks.
    pub radius: Vec<(i32, f64)>,
    pub iterations: u8,
    /// Bit 0 is horizontal, bit 1 vertical.
    pub axes: u8,
    pub repeat: bool,
    pub size: [u16; 2],
}

type BlurResult = Result<Option<NestedBlur>, &'static str>;

fn settings(iterations: V, dimensions: V, repeat: V) -> Option<(u8, u8, bool)> {
    let (V::Number(n), V::Index(menu), V::Bool(repeat)) = (iterations, dimensions, repeat) else { return None };
    if !(1.0..=50.).contains(&n) || n.fract() != 0. {
        return None;
    }
    let axes = match menu {
        1 => 3,
        2 => 1,
        3 => 2,
        _ => return None,
    };
    Some((n as u8, axes, repeat))
}

fn radius_track<'f, 'a>(
    p: &Project<'f, 'a>,
    layer: craft_aep::Layer<'f, 'a>,
    h: &CompHeader,
    delay: i32,
    field: &EffectParam<'f, 'a>,
) -> Result<Vec<(i32, f64)>, &'static str> {
    let base = match field.value() {
        Some(V::Number(v)) => Some(v),
        _ => None,
    };
    let prop = field.stored();
    if let Some(q) = prop.filter(|q| q.expression_enabled() == Some(true)) {
        let body = q.expression().ok_or("av_box_blur_expression")?;
        // A dynamic base cannot be replaced by the first key.
        let value = crate::composition::controllers::effect_scalar(p, layer, h, &body, if field.is_animated() { None } else { base })
            .ok_or("av_box_blur_expression")?;
        return Ok(vec![(0, value)]);
    }
    if !field.is_animated() {
        return Ok(vec![(0, base.ok_or("av_box_blur_value")?)]);
    }
    let q = prop.filter(|q| q.time_scale() == Some(h.time_base.timescale) && q.dims() == Some(1)).ok_or("av_box_blur_clock")?;
    let mut track = crate::composition::curves::keys(q, |v| v.first().copied()).ok_or("av_box_blur_keys")?;
    super::timing::shift(layer, h.time_base.timescale, delay, &mut [&mut track], &mut vec![]).map_err(|_| "av_box_blur_clock")?;
    Ok(track)
}

pub(super) fn box_blur<'f, 'a>(p: &Project<'f, 'a>, layer: craft_aep::Layer<'f, 'a>, h: &CompHeader, delay: i32, size: [u16; 2]) -> BlurResult {
    let effects = layer.effects();
    let mut candidates = effects.iter().filter(|e| matches!(e.match_name(), "ADBE Box Blur2" | "ADBE Box Blur") && e.enabled() != Some(false));
    let Some(effect) = candidates.next() else { return Ok(None) };
    if candidates.next().is_some() {
        return Err("av_box_blur_stack");
    }
    if effect.match_name() != "ADBE Box Blur2" {
        return Err("av_box_blur_legacy");
    }
    if effect.enabled() != Some(true) || !layer.header().is_some_and(|v| v.is_effects_enabled()) {
        return Err("av_box_blur_disabled");
    }
    let params = p.effect_params(effect);
    let param = |index, kind| {
        let mut iter = params.iter().filter(|v| v.index == index && v.kind == kind);
        let field = iter.next().ok_or("av_box_blur_definition")?;
        if iter.next().is_some() {
            return Err("av_box_blur_duplicate");
        }
        Ok(field)
    };
    let fixed = |i, k| {
        let field = param(i, k)?;
        if field.is_animated() || field.stored().is_some_and(|q| q.expression_enabled() == Some(true)) {
            return Err("av_box_blur_dynamic_menu");
        }
        field.value().ok_or("av_box_blur_setting")
    };
    let (iterations, axes, repeat) = settings(fixed(2, K::IntSlider)?, fixed(3, K::Popup)?, fixed(4, K::Checkbox)?).ok_or("av_box_blur_setting")?;
    let radius = radius_track(p, layer, h, delay, param(1, K::FixedSlider)?)?;
    if radius.is_empty() || radius.iter().any(|k| !(0.0..=30000.).contains(&k.1)) {
        return Err("av_box_blur_range");
    }
    Ok(Some(NestedBlur { radius, iterations, axes, repeat, size }))
}

pub(super) fn attach_blur(l: &mut Layer, blur: &BlurResult) {
    // Partial paths have independently estimated alpha. Filtering a
    // fragment spreads missing matte coverage into neighbouring pixels.
    if matches!(blur, Ok(Some(_))) && l.matte_loss.contains(&"approximate_matte_bounds") {
        l.literal.fx_channels.insert("av_box_blur_partial_matte");
        return;
    }
    let tag = match blur {
        Ok(None) => return,
        Err(tag) => *tag,
        Ok(Some(blur)) => {
            if let Some(space) = l.literal.spaces.first_mut() {
                space.blur = Some(blur.clone());
                if blur.radius.len() > 1 {
                    l.literal.fx_channels.insert("av_box_blur_animated");
                }
                if blur.radius.iter().all(|k| k.1 == 0.) {
                    l.literal.fx_channels.insert("av_box_blur_zero");
                }
                "av_box_blur_projected"
            } else {
                "av_box_blur_space"
            }
        }
    };
    l.literal.fx_channels.insert(tag);
}

#[test]
fn box_blur_uses_one_based_popup_and_typed_checkbox() {
    for (menu, axes) in [(1, 3), (2, 1), (3, 2)] {
        assert_eq!(settings(V::Number(3.), V::Index(menu), V::Bool(true)), Some((3, axes, true)));
    }
    assert_eq!(settings(V::Number(3.), V::Index(0), V::Bool(false)), None);
    assert_eq!(settings(V::Number(1.5), V::Index(1), V::Bool(false)), None);
    assert_eq!(settings(V::Number(3.), V::Index(1), V::Number(1.)), None);
}

#[derive(Clone, Debug, PartialEq)]
pub struct NestedSpace {
    /// Active Fast Box Blur on the precomposition, before its transform.
    pub blur: Option<NestedBlur>,
    /// Root-time samples of position XY, anchor XY, scale XY in percent,
    /// and clockwise rotation in degrees. Position and anchor are pixels.
    pub motion: Track,
    /// Paths in the child composition, measured from its top left.
    pub masks: Vec<Mask>,
    /// Indices in Layer::masks replaced by these masks, in the same order.
    pub projected: Vec<usize>,
}

impl Layer {
    /// Outermost first, aligned with nested_groups. Empty for a legacy
    /// projection or when an additional spatial parent would require shear.
    pub fn nested_spaces(&self) -> &[NestedSpace] {
        &self.literal.spaces
    }

    /// Motion of the child before nesting, using the same layout as
    /// NestedSpace::motion. Leaf anchor adjustments are already in position.
    pub fn local_motion(&self) -> &[(i32, [f64; 7])] {
        &self.literal.local_motion
    }
}

pub(super) fn fallback(layer: &mut Layer) {
    layer.literal.spaces.clear();
    layer.literal.local_motion.clear();
    layer.literal.fx_channels.insert("nested_space_fallback");
}

fn bounded(v: [f64; 7]) -> Option<[f64; 7]> {
    (v.iter().all(|x| x.abs() <= 100_000.) && v[4].abs() <= 1000. && v[5].abs() <= 1000.).then_some(v)
}

fn samples(m: &Motion<'_>) -> Option<Track> {
    // Keep subframe key boundaries, including those of the anchor. Angles
    // interpolate as authored turns, not as coefficients of a matrix.
    let mut times = vec![0];
    times.extend(m.positions.iter().chain(m.anchors).map(|k| k.0));
    times.extend(m.scales.iter().chain(m.widths).chain(m.rotations).map(|k| k.0));
    times.retain(|&t| t >= 0);
    times.sort_unstable();
    times.dedup();
    if times.len() > 512 {
        return None;
    }
    times
        .into_iter()
        .map(|t| {
            let value = |keys: &[(i32, f64)], base| interpolate(keys, t, |a, b, u| a + (b - a) * u).unwrap_or(base);
            let [x, y] = interpolate(m.positions, t, mix).unwrap_or([m.origin[0], m.origin[1]]);
            let [ax, ay] = interpolate(m.anchors, t, mix).unwrap_or([m.anchor[0], m.anchor[1]]);
            let sy = value(m.scales, m.scale);
            let sx = m.width.map_or(sy, |base| value(m.widths, base));
            Some((t, bounded([x, y, ax, ay, sx, sy, value(m.rotations, m.rotation)])?))
        })
        .collect()
}

fn leaf_motion(l: &Layer) -> Option<Track> {
    if l.grid_shear_keys().iter().any(|k| k.1 != 0.) {
        return None;
    }
    samples(&Motion {
        origin: [l.position[0], l.position[1], 0.],
        positions: &l.positions,
        anchor: [0.; 3],
        anchors: &[],
        scale: l.scale,
        scales: &l.keys,
        width: l.horizontal_scale(),
        widths: l.horizontal_keys(),
        rotation: l.rotation,
        rotations: &l.rotations,
        opacity: 100.,
        fades: &[],
    })
}

pub(super) fn capture(l: &mut Layer, m: &Motion<'_>, masks: &[Mask], canvas: [u16; 2], source: [u16; 2]) -> Option<()> {
    if l.literal.spaces.len() + 1 != l.literal.groups.len() || canvas.contains(&0) || source.contains(&0) {
        return None;
    }
    if l.literal.spaces.is_empty() {
        l.literal.local_motion = leaf_motion(l)?;
    }
    // attach_nested appended one projected mask per source path. Other
    // masks (including subsequent mattes) stay on the editable leaf.
    let start = l.masks.len().checked_sub(masks.len())?;
    let projected = (start..l.masks.len()).collect();
    let ratio = [f64::from(source[0]) / f64::from(canvas[0]), f64::from(source[1]) / f64::from(canvas[1])];
    let mut masks = masks.to_vec();
    for mask in &mut masks {
        for v in mask.keys.iter_mut().flat_map(|k| &mut k.1) {
            for (i, x) in v.iter_mut().enumerate() {
                *x *= ratio[i % 2];
                if !x.is_finite() || x.abs() > 100_000. {
                    return None;
                }
            }
        }
    }
    l.literal.spaces.insert(0, NestedSpace { motion: samples(m)?, masks, projected, blur: None });
    Some(())
}

// Same-comp parents act on the AV layer's position around their own
// anchor. A reflected parent reverses the direction of the child turn.
fn inherit(a: [f64; 7], b: [f64; 7]) -> Option<[f64; 7]> {
    let [px, py, ax, ay, sx, sy, turn] = a;
    let [x, y, cx, cy, w, h, angle] = b;
    let (sin, cos) = turn.to_radians().sin_cos();
    let (u, v) = ((x - ax) * sx / 100., (y - ay) * sy / 100.);
    let (kx, ky, rotation) = if sx == sy {
        (sx, sy, angle)
    } else if sx == -sy {
        (sx, sy, -angle)
    } else if angle % 180. == 0. {
        (sx, sy, angle)
    } else if angle % 90. == 0. {
        (sy, sx, angle)
    } else {
        return None;
    };
    bounded([px + cos * u - sin * v, py + sin * u + cos * v, cx, cy, w * kx / 100., h * ky / 100., turn + rotation])
}

pub(super) fn parent_motion(space: &mut NestedSpace, m: &Motion<'_>, clock: craft_aep::TimeBase, duration: craft_aep::Rational) -> Option<()> {
    let parent = samples(m)?;
    let mut times: Vec<_> = parent.iter().chain(&space.motion).map(|k| k.0).collect();
    if !m.rotations.is_empty() || !m.scales.is_empty() || !m.widths.is_empty() {
        let end = super::timing::ticks(duration, clock.timescale).ok()?;
        let step = i32::try_from(clock.frame_duration).ok()?;
        if step <= 0 || end <= 0 || end / step >= 512 {
            return None;
        }
        times.extend((0..end).step_by(step as usize));
        times.push(end);
    }
    times.sort_unstable();
    times.dedup();
    if times.len() > 512 {
        return None;
    }
    space.motion =
        times.into_iter().map(|t| Some((t, inherit(interpolate(&parent, t, mix)?, interpolate(&space.motion, t, mix)?)?))).collect::<Option<_>>()?;
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parent_turn_preserves_child_anchor_and_rejects_shear() {
        let child = [20., 15., 8., 6., 50., 75., 30.];
        let parent = [100., 40., 10., 5., 200., 200., 90.];
        assert_eq!(inherit(parent, child), Some([80., 60., 8., 6., 100., 150., 120.]));
        let mut skew = parent;
        skew[4] = 150.;
        assert!(inherit(skew, child).is_none());
    }
}
