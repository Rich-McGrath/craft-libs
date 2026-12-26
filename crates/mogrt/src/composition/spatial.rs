//! Spatial side of a partial projection. A mask stays in the AV source
//! canvas and the instance transform maps that canvas into its owner.
use super::{Layer, sampled::Motion};
use crate::composition::masks::{Mask, interpolate, mix};

type Track = Vec<(i32, [f64; 7])>;

#[derive(Clone, Debug, PartialEq)]
pub struct NestedSpace {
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
    l.literal.spaces.insert(0, NestedSpace { motion: samples(m)?, masks, projected });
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
