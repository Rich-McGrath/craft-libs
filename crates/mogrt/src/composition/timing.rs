//! Partial projection only. Parent transforms stay on their own clock.
//! Move child curves only when every key has an exact presentation tick.
use super::{Layer, R};
use craft_aep::{Interpolation, LayerHeader, PropNode, Rational};

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mapping_never_rounds_a_key_or_wraps_an_offset() {
        let mut window = Window { scale: (3, 2), delay: 0, visible: None, source: Rational { num: 2, den: 1 }, remap: true };
        assert_eq!(window.map(1024), Ok(1536));
        assert_eq!(window.map(1025), Err(R::Timing));
        window.scale = (1, 1);
        window.delay = 12;
        assert_eq!(window.map(0), Ok(12));
        assert_eq!(window.map(i32::MAX), Err(R::Timing));
    }
}

pub(super) fn ticks(t: Rational, clock: u32) -> Result<i32, R> {
    let n = i128::from(t.num) * i128::from(clock);
    let d = i128::from(t.den);
    if d <= 0 || clock == 0 || n % d != 0 {
        return Err(R::TimingClock);
    }
    i32::try_from(n / d).map_err(|_| R::TimingClock)
}

#[derive(Clone, Copy, Debug)]
pub(in crate::composition) struct Window {
    pub visible: Option<(i32, i32)>,
    pub delay: i32,
    pub source: Rational,
    pub remap: bool,
    scale: (i32, i32),
}

impl Window {
    pub fn new(h: &LayerHeader, duration: Rational, clock: u32, partial: bool) -> Result<Self, R> {
        let unchanged = Self { visible: None, delay: 0, source: duration, remap: false, scale: (1, 1) };
        if h.start.num == 0 && h.in_relative.num == 0 && super::covers(h.out_relative, duration) {
            return Ok(unchanged);
        }
        if !partial {
            return Err(R::Timing);
        }
        let end = ticks(duration, clock)?;
        let delay = ticks(h.start, clock)?;
        let start = ticks(h.in_point().ok_or(R::TimingWindow)?, clock)?.max(0);
        let stop = ticks(h.out_point().ok_or(R::TimingWindow)?, clock)?.min(end);
        if start < delay || start >= stop {
            return Err(R::TimingWindow);
        }
        Ok(Self { visible: Some((start, stop)), delay, source: Rational { num: i64::from(stop) - i64::from(delay), den: clock.into() }, ..unchanged })
    }

    pub fn with_remap(mut self, layer: craft_aep::Layer<'_, '_>, clock: u32) -> Result<Self, R> {
        let Some(PropNode::Property(p)) = layer.properties().and_then(|g| g.get("ADBE Time Remapping")) else { return Ok(self) };
        if !p.is_animated() {
            return Ok(self);
        }
        let list = p.keys().ok_or(R::TimingRemap)?;
        if self.delay != 0 || list.len() != 2 || p.time_scale() != Some(clock) {
            return Err(R::TimingRemap);
        }
        let mut records = list.keyframes();
        let a = records.next().ok_or(R::TimingRemap)?;
        let b = records.next().ok_or(R::TimingRemap)?;
        let end = b.time_units().ok_or(R::TimingRemap)?;
        let source = b.scalar_value().ok_or(R::TimingRemap)? * f64::from(clock);
        if a.time_units() != Some(0)
            || a.scalar_value() != Some(0.)
            || end != ticks(self.source, clock)?
            || a.interpolation_out() != Some(Interpolation::Linear)
            || b.interpolation_in() != Some(Interpolation::Linear)
            || !(1.0..=f64::from(i32::MAX)).contains(&source)
            || (source - source.round()).abs() > 1e-6
        {
            return Err(R::TimingRemap);
        }
        let last = source.round() as i32;
        self.source = Rational { num: last.into(), den: clock.into() };
        self.scale = (end, last);
        self.remap = true;
        Ok(self)
    }

    fn map(&self, t: i32) -> Result<i32, R> {
        let n = i64::from(t) * i64::from(self.scale.0);
        let d = i64::from(self.scale.1);
        if d <= 0 || n % d != 0 {
            return Err(R::Timing);
        }
        i32::try_from(n / d).ok().and_then(|t| t.checked_add(self.delay)).ok_or(R::Timing)
    }

    pub fn apply(&self, l: &mut Layer) -> Result<(), R> {
        if self.delay != 0 || self.scale.0 != self.scale.1 {
            for t in l
                .keys
                .iter_mut()
                .chain(&mut l.opacities)
                .chain(&mut l.rotations)
                .map(|k| &mut k.0)
                .chain(l.positions.iter_mut().map(|k| &mut k.0))
                .chain(l.masks.iter_mut().flat_map(|m| m.keys.iter_mut().map(|k| &mut k.0)))
            {
                *t = self.map(*t)?;
            }
        }
        clip(&mut l.keys, blend)?;
        clip(&mut l.rotations, blend)?;
        clip(&mut l.opacities, blend)?;
        clip(&mut l.positions, point)?;
        for mask in &mut l.masks {
            if let Some((t, _)) = mask.keys.first_mut()
                && *t < 0
            {
                *t = 0;
                if mask.keys.len() > 1 {
                    return Err(R::TimingRemap);
                }
            }
        }
        if let Some(k) = l.keys.first() {
            l.scale = k.1;
        }
        if let Some(k) = l.rotations.first() {
            l.rotation = k.1;
        }
        if let Some(k) = l.opacities.first() {
            l.opacity = k.1;
        }
        if let Some(k) = l.positions.first() {
            l.position = k.1;
        }
        let mut range = self.visible;
        if let Some((a, b)) = l.literal.visible_time_range {
            let (mut a, mut b) = (self.map(a)?, self.map(b)?);
            if let Some((start, end)) = range {
                a = a.max(start);
                b = b.min(end);
            }
            if a >= b {
                return Err(R::TimingWindow);
            }
            range = Some((a, b));
        }
        l.literal.visible_time_range = range;
        Ok(())
    }
}

fn blend(a: f64, b: f64, f: f64) -> f64 {
    a + (b - a) * f
}
fn point(a: [f64; 2], b: [f64; 2], f: f64) -> [f64; 2] {
    [blend(a[0], b[0], f), blend(a[1], b[1], f)]
}

fn clip<T: Copy>(keys: &mut Vec<(i32, T)>, lerp: fn(T, T, f64) -> T) -> Result<(), R> {
    let i = keys.partition_point(|k| k.0 < 0);
    if i == 0 {
        return Ok(());
    }
    let (a, v) = keys[i - 1];
    let first = match keys.get(i) {
        Some(&(0, _)) => None,
        Some(&(b, w)) if b > 0 => Some(lerp(v, w, -f64::from(a) / (f64::from(b) - f64::from(a)))),
        Some(_) => return Err(R::TimingClock),
        None => Some(v),
    };
    keys.drain(..i);
    if let Some(value) = first {
        keys.insert(0, (0, value));
    }
    Ok(())
}

pub(in crate::composition) fn shift(
    layer: craft_aep::Layer<'_, '_>,
    clock: u32,
    delay: i32,
    curves: &mut [&mut Vec<(i32, f64)>],
    positions: &mut Vec<(i32, [f64; 2])>,
) -> Result<(), R> {
    if delay == 0 {
        return Ok(());
    }
    for name in ["ADBE Position", "ADBE Scale", "ADBE Opacity", "ADBE Rotate Z"] {
        if let Some(PropNode::Property(p)) = layer.properties().and_then(|g| g.find(&["ADBE Transform Group", name]))
            && p.is_animated()
            && p.time_scale() != Some(clock)
        {
            return Err(R::TimingClock);
        }
    }
    for t in curves.iter_mut().flat_map(|curve| curve.iter_mut().map(|k| &mut k.0)).chain(positions.iter_mut().map(|k| &mut k.0)) {
        *t = t.checked_add(delay).ok_or(R::TimingClock)?;
    }
    for curve in curves {
        clip(curve, blend)?;
    }
    clip(positions, point)
}
