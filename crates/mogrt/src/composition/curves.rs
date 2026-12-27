//! Sample bounded cubic motion in composition time. The typed reader
//! expresses temporal velocities in stored units per second.
use craft_aep::{Interpolation as I, Keyframe, Property, SpatialKey};

fn cubic(p: [f64; 4], t: f64) -> f64 {
    let [a, b, c, d] = p;
    let u = 1. - t;
    u * u * u * a + 3. * u * u * t * b + 3. * u * t * t * c + t * t * t * d
}

pub(super) struct Ease {
    time: [f64; 4],
    value: [f64; 4],
}
impl Ease {
    fn new(a: f64, b: f64, seconds: f64, out: Option<(f64, f64)>, incoming: Option<(f64, f64)>) -> Option<Self> {
        let linear = ((b - a) / seconds, 1. / 3.);
        let (m, x) = out.unwrap_or(linear);
        let (n, y) = incoming.unwrap_or(linear);
        if !(0.0..=1.).contains(&x) || !(0.0..=1.).contains(&y) || !m.is_finite() || !n.is_finite() {
            return None;
        }
        Some(Self { time: [0., x, 1. - y, 1.], value: [a, a + seconds * m * x, b - seconds * n * y, b] })
    }
    // The typed mask-path key exposes one pair of influence handles.
    // At zero endpoint speeds or zero handle widths they describe normalized progress regardless
    // of the path's spatial units. Do not guess the units of nonzero speeds.
    pub(super) fn contour(out: Option<(f64, f64)>, incoming: Option<(f64, f64)>) -> Option<Self> {
        if out.into_iter().chain(incoming).any(|(v, width)| v != 0. && width != 0.) {
            return None;
        }
        Self::new(0., 1., 1., out, incoming)
    }
    // In partial vector previews a single stopped end is meaningful even
    // when the opposite velocity has no established spatial units. Retain
    // both time handles and use the secant slope only on the unknown end.
    // Require ordered controls so this cannot overshoot the source contour.
    pub(super) fn stopped_end(out: Option<(f64, f64)>, incoming: Option<(f64, f64)>) -> Option<Self> {
        let (a, x) = out?;
        let (b, y) = incoming?;
        if !(a >= 0. && b >= 0. && a.is_finite() && b.is_finite() && x > 0. && y > 0. && x + y <= 1.) || (a == 0.) == (b == 0.) {
            return None;
        }
        let slope = |v| if v == 0. { 0. } else { 1. };
        Self::new(0., 1., 1., Some((slope(a), x)), Some((slope(b), y)))
    }

    pub(super) fn at(&self, t: f64) -> f64 {
        let (mut lo, mut hi) = (0., 1.);
        for _ in 0..32 {
            let k = (lo + hi) * 0.5;
            if cubic(self.time, k) < t {
                lo = k;
            } else {
                hi = k;
            }
        }
        cubic(self.value, (lo + hi) * 0.5)
    }
}

// Position uses one temporal speed along the spatial cubic. Approximate
// arc length with a fixed table, including the exact endpoints.
struct Path {
    xy: Vec<[f64; 4]>,
    length: [f64; 65],
}
impl Path {
    fn new(a: SpatialKey, b: SpatialKey) -> Option<Self> {
        if a.value.len() != b.value.len() || !(2..=3).contains(&a.value.len()) {
            return None;
        }
        let mut xy = Vec::new();
        for (i, &x) in a.value.iter().enumerate() {
            let y = b.value[i];
            let p = [x, x + a.out_tangent.get(i)?, y + b.in_tangent.get(i)?, y];
            if !p.iter().all(|v| v.abs() <= 300_000.) {
                return None;
            }
            xy.push(p);
        }
        let mut length = [0.; 65];
        for j in 1..=64 {
            let u = j as f64 / 64.;
            let dist = xy.iter().map(|v| (cubic(*v, u) - cubic(*v, u - 1. / 64.)).powi(2)).sum::<f64>().sqrt();
            length[j] = length[j - 1] + dist;
        }
        Some(Self { xy, length })
    }
    fn at(&self, s: f64) -> Vec<f64> {
        let j = self.length.partition_point(|&v| v < s).clamp(1, 64);
        let diff = self.length[j] - self.length[j - 1];
        let f = if diff > 0. { ((s - self.length[j - 1]) / diff).clamp(0., 1.) } else { 0. };
        self.xy.iter().map(|p| cubic(*p, (j as f64 - 1. + f) / 64.)).collect()
    }
}

pub(super) fn ease(a: Keyframe<'_>, b: Keyframe<'_>, i: usize, d: f64, x: f64, y: f64) -> Option<Ease> {
    let out = if a.interpolation_out()? == I::Bezier {
        let e = a.ease_component(i)?;
        Some((e.out_speed, e.out_influence))
    } else {
        None
    };
    let incoming = if b.interpolation_in()? == I::Bezier {
        let e = b.ease_component(i)?;
        Some((e.in_speed, e.in_influence))
    } else {
        None
    };
    Ease::new(x, y, d, out, incoming)
}

pub(super) fn keys<T>(p: Property<'_, '_>, convert: impl Fn(&[f64]) -> Option<T>) -> Option<Vec<(i32, T)>> {
    let list = p.keys()?;
    if list.len() > 512 || list.is_empty() {
        return None;
    }
    let frames = list.keyframes().collect::<Vec<_>>();
    if frames.len() != list.len() {
        return None;
    }
    let mut out = Vec::new();
    let sample = |v: &[f64]| if v.iter().all(|n| n.abs() <= 100_000.) { convert(v) } else { None };
    for (i, &a) in frames.iter().enumerate() {
        let start = a.time_units()?;
        let x = a.value()?;
        if start < 0 || out.len() >= 512 || matches!(a.interpolation_in()?, I::Other(_)) || matches!(a.interpolation_out()?, I::Other(_)) {
            return None;
        }
        out.push((start, sample(&x)?));
        let Some(&b) = frames.get(i + 1) else { continue };
        let end = b.time_units()?;
        if end <= start {
            return None;
        }
        if a.interpolation_out()? == I::Hold {
            if end - start > 1 {
                out.push((end - 1, sample(&x)?));
            }
            continue;
        }
        let curved = match (a.spatial(), b.spatial()) {
            (Some(left), Some(right)) if left.out_tangent.iter().chain(&right.in_tangent).any(|v| *v != 0.) => Some(Path::new(left, right)?),
            _ => None,
        };
        if a.interpolation_out()? == I::Linear && b.interpolation_in()? == I::Linear && curved.is_none() {
            continue;
        }
        let clock = p.time_scale()?;
        if clock == 0 || a.is_roving() == Some(true) || b.is_roving() == Some(true) {
            return None;
        }
        let d = f64::from(end - start) / f64::from(clock);
        let y = b.value()?;
        if x.len() != y.len() {
            return None;
        }
        let spatial = match (a.spatial(), b.spatial()) {
            (Some(left), Some(right)) => Some(match curved {
                Some(path) => path,
                None => Path::new(left, right)?,
            }),
            (None, None) => None,
            _ => return None,
        };
        let curves = if let Some(path) = &spatial {
            vec![ease(a, b, 0, d, 0., path.length[64])?]
        } else {
            x.iter().zip(y).enumerate().map(|(i, (&u, v))| ease(a, b, i, d, u, v)).collect::<Option<Vec<_>>>()?
        };
        let count = (end - start).min(32);
        for j in 1..count {
            if out.len() >= 512 {
                return None;
            }
            let offset = i32::try_from(i64::from(end - start) * i64::from(j) / i64::from(count)).ok()?;
            let ratio = f64::from(offset) / f64::from(end - start);
            let v = if let Some(path) = &spatial { path.at(curves.first()?.at(ratio)) } else { curves.iter().map(|c| c.at(ratio)).collect() };
            out.push((start + offset, sample(&v)?));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn zero_influence_has_no_velocity_contribution() {
        let a = Ease::contour(Some((23., 0.)), Some((0., 0.4)));
        let b = Ease::contour(Some((0., 0.)), Some((0., 0.4)));
        assert!(a.zip(b).is_some_and(|(a, b)| a.at(0.25) == b.at(0.25)));
        assert!(Ease::contour(Some((23., 0.2)), None).is_none());
        assert!(Ease::contour(Some((f64::NAN, 0.)), None).is_none());
    }
    #[test]
    fn stopped_end_preview_is_monotonic_and_requires_one_known_stop() {
        let sample = |a, b| Ease::stopped_end(Some((a, 0.25)), Some((b, 0.25)));
        assert!(sample(0., 12.).is_some_and(|e| e.at(0.25) < 0.25 && e.at(0.25) < e.at(0.5) && e.at(0.75) < 1.));
        assert!(sample(5., 0.).is_some_and(|e| e.at(0.75) > 0.75));
        for bad in [-1., f64::INFINITY, f64::NAN, 0.] {
            assert!(sample(bad, 0.).is_none());
        }
        assert!(sample(1., 2.).is_none());
        assert!(Ease::stopped_end(Some((0., 0.9)), Some((10., 0.5))).is_none());
    }

    #[test]
    fn spatial_tangents_follow_arc_length() {
        let point = |x| SpatialKey {
            auto_bezier_flag: 0,
            segment_length: 0.,
            ease: [0.; 4],
            value: vec![x, 0.],
            in_tangent: vec![0., 100.],
            out_tangent: vec![0., 100.],
        };
        assert!(Path::new(point(0.), point(100.)).is_some_and(|p| {
            let mid = p.at(p.length[64] / 2.);
            (mid[0] - 50.).abs() < 1e-6 && (mid[1] - 75.).abs() < 1e-6
        }));
    }
    #[test]
    fn ease_samples_time_before_value_and_preserves_direction() {
        assert!(Ease::new(100., 0., 1., Some((0., 1. / 3.)), Some((0., 1. / 3.))).is_some_and(|e| (e.at(0.25) - 84.375).abs() < 1e-6));
        assert!(Ease::new(0., 1., 1., Some((0., 0.8)), Some((0., 0.1))).is_some_and(|e| e.at(0.5) < 0.3));
        assert!(Ease::new(0., 1., 1., Some((0., 1.2)), None).is_none());
    }
}
