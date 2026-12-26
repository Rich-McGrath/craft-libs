//! Frame-grid projection for partial placement only. Do not round source
//! key boundaries to frames. Every contributing breakpoint is also sampled.
use super::{Layer, PositionKey, R};
use craft_aep::{Rational, TimeBase, ValueSource};

pub(super) struct Extra {
    pub angles: Vec<(i32, f64)>,
    pub anchors: Vec<PositionKey>,
}
impl Extra {
    pub fn read(layer: craft_aep::Layer<'_, '_>, t: &craft_aep::Transform, units: [f64; 2], clock: u32, delay: i32) -> Result<Self, R> {
        if t.position.source == ValueSource::Unreadable {
            return Err(R::TransformPosition);
        }

        if t.anchor_fraction.source == ValueSource::Unreadable {
            return Err(R::TransformAnchor);
        }
        if t.rotation_degrees.source == ValueSource::Unreadable || !(0.0..=100_000.).contains(&t.rotation_degrees.value.abs()) {
            return Err(R::TransformRotation);
        }
        let mut angles =
            super::layers::linear_keys(layer, t.rotation_degrees.source, "ADBE Rotate Z", |v| v.first().copied()).ok_or(R::TransformRotation)?;
        let mut anchors = super::layers::linear_keys(layer, t.anchor_fraction.source, "ADBE Anchor Point", |v| {
            let a = [*v.first()? * units[0], *v.get(1)? * units[1]];
            a.iter().all(|x| x.abs() <= 100_000.).then_some(a)
        })
        .ok_or(R::TransformAnchor)?;
        super::timing::shift(layer, clock, delay, &mut [&mut angles], &mut anchors)?;
        Ok(Self { angles, anchors })
    }
    pub fn animated(&self) -> usize {
        usize::from(!self.angles.is_empty()) + usize::from(!self.anchors.is_empty())
    }
}

pub(super) struct Motion<'a> {
    pub anchor: [f64; 3],
    pub anchors: &'a [PositionKey],
    pub origin: [f64; 3],
    pub positions: &'a [PositionKey],
    pub width: Option<f64>,
    pub widths: &'a [(i32, f64)],
    pub scale: f64,
    pub scales: &'a [(i32, f64)],
    pub rotation: f64,
    pub rotations: &'a [(i32, f64)],
    pub opacity: f64,
    pub fades: &'a [(i32, f64)],
}

fn sample<T: Copy>(keys: &[(i32, T)], base: T, t: i32, mix: fn(T, T, f64) -> T) -> T {
    let n = keys.partition_point(|k| k.0 < t);
    match (keys[..n].last(), keys.get(n)) {
        (None, None) => base,
        (Some(k), None) | (None, Some(k)) => k.1,
        (Some((a, x)), Some((b, y))) => mix(*x, *y, f64::from(t - *a) / f64::from(*b - *a)),
    }
}
fn scalar(x: f64, y: f64, u: f64) -> f64 {
    x + (y - x) * u
}
fn pair(x: [f64; 2], y: [f64; 2], u: f64) -> [f64; 2] {
    [scalar(x[0], y[0], u), scalar(x[1], y[1], u)]
}

impl Layer {
    /// Horizontal shear in grid-local coordinates before scale and rotation.
    pub fn grid_shear_keys(&self) -> &[(i32, f64)] {
        &self.literal.grid_shear
    }
}

// Carry residual shear separately. Orthogonalize the transformed axes while preserving the
// horizontal basis and signed area. Apply the angular correction to the
// authored turn so a crossing of +/-180 degrees cannot add a full spin.
fn grid_axes(turn: f64, x: f64, y: f64) -> Result<(f64, f64, f64), R> {
    if ![x, y].iter().all(|v| v.is_finite() && v.abs() >= 1e-6) || !turn.is_finite() {
        return Err(R::ScaleShear);
    }
    let (s, c) = turn.to_radians().sin_cos();
    let width = (x * c).hypot(y * s).copysign(x);
    let correction = ((y.abs() - x.abs()) * s * c).atan2(x.abs() * c * c + y.abs() * s * s);
    let rotation = (turn + correction.to_degrees()) * (x * y).signum();
    Ok((rotation, width, x * y / width))
}

impl Motion<'_> {
    pub fn needs_samples(&self, l: &Layer) -> bool {
        self.width.is_some()
            || l.literal.width.is_some()
            || self.scale < 0.
            || l.scale < 0.
            || self.scales.iter().chain(&l.keys).any(|k| k.1 < 0.)
            || self.nonlinear(l)
    }
    fn nonlinear(&self, l: &Layer) -> bool {
        !self.anchors.is_empty()
            || !self.rotations.is_empty()
            || (!self.scales.is_empty() && (!l.positions.is_empty() || !l.keys.is_empty()))
            || (!self.fades.is_empty() && !l.opacities.is_empty())
    }

    pub fn apply(&self, l: &mut Layer, clock: TimeBase, duration: Rational) -> Result<(), R> {
        let step = i32::try_from(clock.frame_duration).map_err(|_| R::TransformSamples)?;
        let end = super::timing::ticks(duration, clock.timescale)?;
        let mirrored = self.width.is_some_and(|x| !self.widths.is_empty() || x == -self.scale)
            && self.widths.len() == self.scales.len()
            && self.widths.iter().zip(self.scales).all(|(x, y)| x.0 == y.0 && x.1 == -y.1);
        let anisotropic = self.width.is_some() && !mirrored;
        let start = sample(&l.rotations, l.rotation, 0, scalar);
        let shear = anisotropic && (start % 90. != 0. || l.rotations.iter().any(|k| k.1 != start));
        if shear && l.grid().is_none() {
            return Err(R::ScaleShear);
        }
        let changing_axes = shear && (!self.widths.is_empty() || !self.scales.is_empty() || !l.rotations.is_empty());
        let grid = self.nonlinear(l) || changing_axes;
        if step <= 0 || end <= 0 || (grid && end / step >= 512) {
            return Err(R::TransformSamples);
        }
        let mut times = if grid { (0..end).step_by(step as usize).collect::<Vec<_>>() } else { vec![0] };
        times.push(end);
        for curve in [self.anchors, self.positions, &l.positions] {
            times.extend(curve.iter().map(|k| k.0));
        }
        for curve in
            [self.widths, &l.literal.width_keys, &l.literal.grid_shear, self.rotations, self.scales, self.fades, &l.rotations, &l.keys, &l.opacities]
        {
            times.extend(curve.iter().map(|k| k.0));
        }
        times.retain(|t| (0..=end).contains(t));
        times.sort_unstable();
        times.dedup();
        if times.len() > 512 {
            return Err(R::TransformSamples);
        }
        let mut positions = Vec::new();
        let mut rotations = Vec::new();
        let mut scales = Vec::new();
        let mut fades = Vec::new();
        let mut widths = Vec::new();
        let mut skews = Vec::new();
        // A reflected uniform parent reverses the local rotation. For
        // unequal magnitudes only axis-aligned child rotations commute
        // (an odd quarter-turn also exchanges the two scale factors).
        let swap = anisotropic && start % 180. != 0.;
        for t in times {
            let pos = sample(&l.positions, l.position, t, pair);
            let origin = sample(self.positions, [self.origin[0], self.origin[1]], t, pair);
            let anchor = sample(self.anchors, [self.anchor[0], self.anchor[1]], t, pair);
            let k = sample(self.scales, self.scale, t, scalar) / 100.;
            let kx = self.width.map_or(k, |v| sample(self.widths, v, t, scalar) / 100.);
            let angle = sample(self.rotations, self.rotation, t, scalar);
            let (sin, cos) = angle.to_radians().sin_cos();
            let (x, y) = ((pos[0] - anchor[0]) * kx, (pos[1] - anchor[1]) * k);
            let pt = [origin[0] + cos * x - sin * y, origin[1] + sin * x + cos * y];
            let turn = sample(&l.rotations, l.rotation, t, scalar);
            let local_turn = turn;
            let (turn, horizontal, vertical) = if shear {
                grid_axes(turn, kx, k)?
            } else {
                (if mirrored { -turn } else { turn }, if swap { k } else { kx }, if swap { kx } else { k })
            };
            let rotation = angle + turn;
            let sy = sample(&l.keys, l.scale, t, scalar);
            let sx = l.literal.width.map_or(sy, |v| sample(&l.literal.width_keys, v, t, scalar));
            let scale = sy * vertical;
            let width = sx * horizontal;
            if shear {
                // Project the transformed second basis onto the first. A
                // pre-existing local shear adds directly to this coefficient.
                let (s, c) = local_turn.to_radians().sin_cos();
                let skew = sample(&l.literal.grid_shear, 0., t, scalar) + (k * k - kx * kx) * s * c * sy / (horizontal * width);
                if skew.is_finite() && skew.abs() <= 1000. {
                    skews.push((t, skew));
                } else {
                    l.literal.fx_channels.insert("grid_shear_approximate");
                    l.literal.skipped_animation = true;
                    skews.push((t, 0.));
                }
            }
            let alpha = sample(self.fades, self.opacity, t, scalar) / 100. * sample(&l.opacities, l.opacity, t, scalar);
            if !pt.iter().all(|v| v.abs() <= 100_000.) {
                return Err(R::TransformPosition);
            }
            if !rotation.is_finite() || rotation.abs() > 100_000. {
                return Err(R::TransformRotation);
            }
            if ![scale, width].iter().all(|x| x.abs() <= 1000.) {
                return Err(R::TransformScale);
            }
            if !(0.0..=100.).contains(&alpha) {
                return Err(R::TransformOpacity);
            }
            positions.push((t, pt));
            rotations.push((t, rotation));
            scales.push((t, scale));
            widths.push((t, width));
            if !l.opacities.is_empty() || !self.fades.is_empty() {
                fades.push((t, alpha));
            }
        }
        l.position = positions[0].1;
        l.rotation = rotations[0].1;
        l.scale = scales[0].1;
        l.literal.width = (scales != widths).then_some(widths[0].1);
        if shear {
            l.literal.grid_shear = skews;
            l.literal.fx_channels.insert("grid_shear_projected");
        }
        if !changing_axes && l.rotations.is_empty() && self.rotations.is_empty() {
            rotations.clear()
        }
        if !changing_axes && l.keys.is_empty() && self.scales.is_empty() && l.literal.width_keys.is_empty() && self.widths.is_empty() {
            scales.clear();
            widths.clear()
        }
        if l.literal.width.is_none() {
            widths.clear()
        }
        l.literal.width_keys = widths;
        if positions.iter().all(|k| k.1 == l.position) {
            positions.clear()
        }
        l.opacity = fades.first().map_or(l.opacity * (self.opacity / 100.), |k| k.1);
        if self.width.is_some() || self.rotation != 0. || !self.rotations.is_empty() {
            l.literal.rotation = Some(l.rotation);
        }
        if self.opacity != 100. || !self.fades.is_empty() {
            l.literal.opacity = Some(l.opacity);
        }
        l.positions = positions;
        l.rotations = rotations;
        l.keys = scales;
        l.opacities = fades;
        Ok(())
    }
}
