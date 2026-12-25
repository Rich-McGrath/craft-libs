//! Partial projection only. Parent transforms stay on their own clock.
//! Move child curves only when every key has an exact presentation tick.
use super::{Layer, R};
use craft_aep::{LayerHeader, PropNode, Rational};

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mapping_never_rounds_a_key_or_wraps_an_offset() {
        let mut window = Window { warp: None, scale: (3, 2), delay: 0, visible: None, source: Rational { num: 2, den: 1 }, remap: true };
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

#[derive(Clone, Debug)]
pub(in crate::composition) struct Window {
    pub visible: Option<(i32, i32)>,
    pub delay: i32,
    pub source: Rational,
    pub remap: bool,
    scale: (i32, i32),
    warp: Option<Warp>,
}

impl Window {
    pub fn new(h: &LayerHeader, duration: Rational, clock: u32, partial: bool) -> Result<Self, R> {
        let unchanged = Self { warp: None, visible: None, delay: 0, source: duration, remap: false, scale: (1, 1) };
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
        let freq = p.time_scale().filter(|v| *v > 0).ok_or(R::TimingClock)?;
        let knots = crate::composition::curves::keys(p, |v| v.first().copied()).ok_or(R::TimingRemap)?;
        let mut pts = Vec::new();
        for (at, seconds) in knots {
            let tick = ticks(Rational { num: at.into(), den: freq.into() }, clock)?.checked_add(self.delay).ok_or(R::TimingClock)?;
            let value = seconds * f64::from(clock);
            if !(0.0..=f64::from(i32::MAX)).contains(&value) {
                return Err(R::TimingRemap);
            }
            pts.push((tick, value));
        }
        let (start, end) = self.visible.unwrap_or((0, ticks(self.source, clock)?));
        let warp = Warp::new(pts, start, end)?;
        let max = warp.0.iter().map(|v| v.1).fold(1., f64::max);
        self.source = Rational { num: max.ceil() as i64, den: clock.into() };
        self.warp = Some(warp);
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
        if let Some(warp) = &self.warp {
            warp.apply(l)?;
        } else if self.delay != 0 || self.scale.0 != self.scale.1 {
            for t in l
                .keys
                .iter_mut()
                .chain(&mut l.literal.width_keys)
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
        clip(&mut l.literal.width_keys, blend)?;
        if let Some(k) = l.literal.width_keys.first() {
            l.literal.width = Some(k.1);
        }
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
            let (mut a, mut b) = if let Some(warp) = &self.warp { warp.window(a, b)? } else { (self.map(a)?, self.map(b)?) };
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
    for name in ["ADBE Anchor Point", "ADBE Position", "ADBE Scale", "ADBE Opacity", "ADBE Rotate Z"] {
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

// Piecewise mapping from presentation ticks to source ticks. Rebuild
// curves at each change in either clock, including reversals and freezes.
#[derive(Clone, Debug)]
struct Warp(Vec<(i32, f64)>);

fn sample<T: Clone>(keys: &[(i32, T)], at: f64, interp: impl Fn(&T, &T, f64) -> T) -> Result<T, R> {
    let i = keys.partition_point(|v| f64::from(v.0) < at);
    if i == 0 {
        return keys.first().map(|p| p.1.clone()).ok_or(R::TimingRemap);
    }
    let (a, x) = &keys[i - 1];
    let Some((b, y)) = keys.get(i) else { return Ok(x.clone()) };
    Ok(interp(x, y, (at - f64::from(*a)) / (f64::from(*b) - f64::from(*a))))
}
impl Warp {
    fn new(mut keys: Vec<(i32, f64)>, start: i32, end: i32) -> Result<Self, R> {
        if keys.is_empty() || start >= end || keys.windows(2).any(|p| p[0].0 >= p[1].0) {
            return Err(R::TimingRemap);
        }
        let value = |t| sample(&keys, f64::from(t), |a, b, f| blend(*a, *b, f));
        let (a, b) = (value(start)?, value(end)?);
        keys.retain(|p| p.0 > start && p.0 < end);
        keys.insert(0, (start, a));
        keys.push((end, b));
        if keys.len() > 512 {
            return Err(R::TimingRemap);
        }
        Ok(Self(keys))
    }
    fn source(&self, t: i32) -> Result<f64, R> {
        sample(&self.0, f64::from(t), |a, b, f| blend(*a, *b, f))
    }
    fn breaks(&self, times: &[i32]) -> Result<Vec<i32>, R> {
        let mut ticks = self.0.iter().map(|x| x.0).collect::<Vec<_>>();
        for p in self.0.windows(2) {
            let ((a, x), (b, y)) = (p[0], p[1]);
            if x == y {
                continue;
            }
            for &u in times {
                let f = (f64::from(u) - x) / (y - x);
                if f > 0. && f < 1. {
                    let at = f64::from(a) + f * f64::from(b - a);
                    ticks.extend([at.floor() as i32, at.ceil() as i32]);
                    if ticks.len() > 2048 {
                        return Err(R::TimingRemap);
                    }
                }
            }
        }
        ticks.sort_unstable();
        ticks.dedup();
        if ticks.len() > 512 {
            return Err(R::TimingRemap);
        }
        Ok(ticks)
    }
    fn retime<T: Clone>(&self, keys: &mut Vec<(i32, T)>, lerp: impl Fn(&T, &T, f64) -> T, limit: usize) -> Result<(), R> {
        if keys.len() < 2 {
            return Ok(());
        }
        let times = self.breaks(&keys.iter().map(|v| v.0).collect::<Vec<_>>())?;
        if times.len() > limit {
            return Err(R::TimingRemap);
        }
        let mut out = Vec::new();
        for t in times {
            out.push((t, sample(keys, self.source(t)?, &lerp)?));
        }
        *keys = out;
        Ok(())
    }
    fn window(&self, lo: i32, hi: i32) -> Result<(i32, i32), R> {
        let cuts = self.breaks(&[lo, hi])?;
        let mut check = cuts.clone();
        let end = self.0.last().ok_or(R::TimingWindow)?.0;
        check.extend(cuts.iter().filter(|&&t| t < end).map(|&t| t + 1));
        check.sort_unstable();
        check.dedup();
        let mut range = None;
        for p in check.windows(2) {
            let t = self.source(p[0])?;
            if t >= f64::from(lo) && t < f64::from(hi) {
                if let Some((_, last)) = range
                    && last != p[0]
                {
                    return Err(R::TimingWindow);
                }
                range = Some((range.map_or(p[0], |(first, _)| first), p[1]));
            }
        }
        range.ok_or(R::TimingWindow)
    }
    fn apply(&self, l: &mut Layer) -> Result<(), R> {
        for curve in [&mut l.keys, &mut l.literal.width_keys, &mut l.rotations, &mut l.opacities] {
            self.retime(curve, |a, b, f| blend(*a, *b, f), 512)?;
        }
        self.retime(&mut l.positions, |a, b, f| point(*a, *b, f), 512)?;
        let mut budget = 8192usize;
        for mask in &mut l.masks {
            let n = mask.keys.first().ok_or(R::Mask)?.1.len().max(1);
            self.retime(
                &mut mask.keys,
                |a, b, f| a.iter().zip(b).map(|(u, v)| std::array::from_fn(|i| blend(u[i], v[i], f))).collect(),
                256.min(budget / n),
            )?;
            budget = budget.checked_sub(mask.keys.len() * n).ok_or(R::Mask)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod warp_tests {
    use super::*;
    #[test]
    fn reversal_and_frozen_source_preserve_key_breaks() -> Result<(), R> {
        let w = Warp::new(vec![(0, 0.), (50, 100.), (80, 100.), (180, 0.)], 0, 180)?;
        let mut keys = vec![(0, 0.), (40, 80.), (100, 0.)];
        w.retime(&mut keys, |a, b, f| blend(*a, *b, f), 512)?;
        assert_eq!(keys, [(0, 0.), (20, 80.), (50, 0.), (80, 0.), (140, 80.), (180, 0.)]);
        assert_eq!(w.window(40, 110)?, (20, 141));
        assert_eq!(w.window(20, 40), Err(R::TimingWindow));
        Ok(())
    }
}
