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
        if t.scale_percent.source == ValueSource::Unreadable
            || t.scale_percent.value[0] != t.scale_percent.value[1]
            || !(0.0..=1000.).contains(&t.scale_percent.value[0])
        {
            return Err(R::TransformScale);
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

impl Motion<'_> {
    pub fn needs_samples(&self, l: &Layer) -> bool {
        !self.anchors.is_empty()
            || !self.rotations.is_empty()
            || (!self.scales.is_empty() && (!l.positions.is_empty() || !l.keys.is_empty()))
            || (!self.fades.is_empty() && !l.opacities.is_empty())
    }

    pub fn apply(&self, l: &mut Layer, clock: TimeBase, duration: Rational) -> Result<(), R> {
        let step = i32::try_from(clock.frame_duration).map_err(|_| R::TransformSamples)?;
        let end = super::timing::ticks(duration, clock.timescale)?;
        if step <= 0 || end <= 0 || end / step >= 512 {
            return Err(R::TransformSamples);
        }
        let mut times = (0..end).step_by(step as usize).collect::<Vec<_>>();
        times.push(end);
        for curve in [self.anchors, self.positions, &l.positions] {
            times.extend(curve.iter().map(|k| k.0));
        }
        for curve in [self.rotations, self.scales, self.fades, &l.rotations, &l.keys, &l.opacities] {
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
        for t in times {
            let pos = sample(&l.positions, l.position, t, pair);
            let origin = sample(self.positions, [self.origin[0], self.origin[1]], t, pair);
            let anchor = sample(self.anchors, [self.anchor[0], self.anchor[1]], t, pair);
            let k = sample(self.scales, self.scale, t, scalar) / 100.;
            let angle = sample(self.rotations, self.rotation, t, scalar);
            let (sin, cos) = angle.to_radians().sin_cos();
            let (x, y) = ((pos[0] - anchor[0]) * k, (pos[1] - anchor[1]) * k);
            let pt = [origin[0] + cos * x - sin * y, origin[1] + sin * x + cos * y];
            let rotation = angle + sample(&l.rotations, l.rotation, t, scalar);
            let scale = k * sample(&l.keys, l.scale, t, scalar);
            let alpha = sample(self.fades, self.opacity, t, scalar) / 100. * sample(&l.opacities, l.opacity, t, scalar);
            if !pt.iter().all(|v| v.abs() <= 100_000.) {
                return Err(R::TransformPosition);
            }
            if !rotation.is_finite() || rotation.abs() > 100_000. {
                return Err(R::TransformRotation);
            }
            if !(0.0..=1000.).contains(&scale) {
                return Err(R::TransformScale);
            }
            if !(0.0..=100.).contains(&alpha) {
                return Err(R::TransformOpacity);
            }
            positions.push((t, pt));
            if !l.rotations.is_empty() || !self.rotations.is_empty() {
                rotations.push((t, rotation));
            }
            if !l.keys.is_empty() || !self.scales.is_empty() {
                scales.push((t, scale));
            }
            if !l.opacities.is_empty() || !self.fades.is_empty() {
                fades.push((t, alpha));
            }
        }
        l.position = positions[0].1;
        l.rotation = rotations.first().map_or(l.rotation + self.rotation, |k| k.1);
        l.scale = scales.first().map_or(l.scale * (self.scale / 100.), |k| k.1);
        l.opacity = fades.first().map_or(l.opacity * (self.opacity / 100.), |k| k.1);
        if self.rotation != 0. || !self.rotations.is_empty() {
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
