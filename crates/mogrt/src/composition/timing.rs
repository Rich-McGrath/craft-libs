//! Partial projection only. Parent transforms stay on their own clock.
//! Move child curves only when every key has an exact presentation tick.
use super::super::literal::Remap;
use super::{Layer, R};
use craft_aep::{LayerHeader, PropNode, Rational};

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vector_and_text_shadows_follow_trim_reverse_and_freeze() -> Result<(), R> {
        use crate::composition::{Content, Shadow};
        let shadow = || Shadow {
            only: false,
            color: [1.; 4],
            opacity: 0.,
            direction: 45.,
            distance: 0.,
            softness: 3.,
            motion: [vec![(0, 0.), (100, 100.)], vec![(0, 45.), (100, 135.)], vec![(0, 0.), (100, 20.)], vec![]],
        };
        let mut vector = super::super::tests::child();
        vector.literal.vector_shadow = Some(shadow());
        let mut text = super::super::tests::child();
        text.content = Content::Text { value: "sample".into(), face: "test".into(), size: 20., fill: [1.; 4], shadow: Some(shadow()) };
        let mut w =
            Window { authored: vec![], warp: None, scale: (1, 1), delay: -50, visible: None, source: Rational { num: 1, den: 1 }, remap: false };
        for l in [&mut vector, &mut text] {
            w.apply(l, 5)?;
        }
        assert_eq!(vector.literal.vector_shadow.as_ref().ok_or(R::Effect)?.opacity, 50.);
        w.warp = Some(Warp::new(vec![(0, 50.), (10, 25.), (15, 25.), (25, 0.)], 0, 25)?);
        for l in [&mut vector, &mut text] {
            w.apply(l, 5)?;
        }
        let a = vector.literal.vector_shadow.as_ref().ok_or(R::Effect)?;
        let Content::Text { shadow: Some(b), .. } = &text.content else { return Err(R::Effect) };
        assert_eq!(a.motion, b.motion);
        for s in [a, b] {
            assert_eq!([s.opacity, s.direction, s.distance, s.softness], [100., 135., 20., 3.]);
            assert_eq!(s.motion[2], [(0, 20.), (10, 15.), (15, 15.), (25, 10.)]);
        }
        Ok(())
    }
    #[test]
    fn measured_receiver_keeps_reverse_motion_only_with_continuous_coverage() -> Result<(), R> {
        use crate::composition::masks::Mask;
        let quad = |x: f64| [[x, 0.], [x + 10., 0.], [x + 10., 10.], [x, 10.]].map(|[x, y]| [x, y, 0., 0., 0., 0.]).to_vec();
        let warp = Warp::new(vec![(0, 100.), (50, 0.)], 0, 50)?;
        let mut l = super::super::tests::child();
        l.literal.fx_channels.extend(["vector_rect_approximate", "vector_rect_measured"]);
        l.matte_loss.push("matte_geometry_projected");
        let receiver = Mask { mode: "add", inverted: false, opacity: 1., feather: 0., expansion: 0., edges: vec![], keys: vec![(0, quad(0.))] };
        let plate = Mask { mode: "subtract", keys: vec![(0, quad(-2.)), (100, quad(4.))], ..receiver.clone() };
        l.masks = vec![receiver, plate];
        warp.apply(&mut l, 5)?;
        assert!(l.literal.fx_channels.contains("matte_remap_overlap_verified"));
        assert_eq!(l.masks[1].keys, [(0, quad(4.)), (50, quad(-2.))]);
        // Both endpoints overlap but the interpolated plate collapses halfway.
        let mut rotated = quad(0.);
        rotated.rotate_left(2);
        l.masks[1].keys = vec![(0, quad(0.)), (100, rotated)];
        assert_eq!(warp.apply(&mut l, 5), Err(R::Mask));
        Ok(())
    }
    #[test]
    fn inverted_preview_requires_shared_space_when_remapped() -> Result<(), R> {
        let mut leaf = super::super::tests::child();
        let warp = Warp::new(vec![(0, 100.), (50, 0.)], 0, 50)?;
        leaf.literal.fx_channels.insert("vector_rect_approximate");
        leaf.matte_loss.push("matte_geometry_projected");
        assert_eq!(warp.apply(&mut leaf, 5), Err(R::Mask));
        leaf.matte_loss.push("matte_ink_anchor_resolved");
        warp.apply(&mut leaf, 5)
    }
    #[test]
    fn group_opacity_survives_transparency_trim_and_reverse_without_moving_outer_keys() -> Result<(), R> {
        let mut leaf = super::super::tests::child();
        leaf.opacity = 60.;
        leaf.opacities = vec![(0, 60.), (100, 80.)];
        assert!(leaf.nested_groups().is_empty());
        assert_eq!(leaf.local_opacity(), (60., leaf.opacities.as_slice()));
        leaf.retain_group(8, 17, 0., &[(0, 0.), (100, 100.)]);
        // Simulate the independent flattened projection. At the first
        // sample the complete leaf is hidden but must stay editable.
        leaf.opacity = 0.;
        leaf.opacities = vec![(0, 0.), (100, 80.)];
        let mut w =
            Window { authored: vec![], warp: None, scale: (1, 1), delay: -50, visible: None, source: Rational { num: 1, den: 1 }, remap: false };
        w.apply(&mut leaf, 5)?;
        assert_eq!(leaf.local_opacity().0, 70.);
        assert_eq!(leaf.local_opacity().1, [(0, 70.), (50, 80.)]);
        assert_eq!(leaf.nested_groups(), [(8, 17, 50., vec![(0, 50.), (50, 100.)])]);
        w.warp = Some(Warp::new(vec![(0, 50.), (20, 0.)], 0, 20)?);
        w.apply(&mut leaf, 5)?;
        leaf.retain_group(1, 17, 25., &[(0, 25.), (20, 75.)]);
        assert_eq!(leaf.local_opacity().0, 80.);
        assert_eq!(leaf.local_opacity().1, [(0, 80.), (20, 70.)]);
        assert_eq!(leaf.nested_groups(), [(1, 17, 25., vec![(0, 25.), (20, 75.)]), (8, 17, 100., vec![(0, 100.), (20, 50.)]),]);
        assert_eq!(leaf.opacities, [(0, 80.), (20, 40.)]);
        Ok(())
    }

    #[test]
    fn nested_mask_tracks_child_canvas_after_reverse_and_anchor_motion() -> Result<(), R> {
        use crate::composition::masks::Mask;
        let mut leaf = super::super::tests::child();
        leaf.positions = vec![(0, [4., 5.]), (100, [8., 5.])];
        let mask = Mask {
            mode: "add",
            inverted: true,
            opacity: 1.,
            feather: 1.,
            expansion: 0.,
            keys: vec![(0, vec![[20., 8., -4., 1., 2., 3.]; 3]), (100, vec![[40., 8., -4., 1., 2., 3.]; 3])],
            edges: vec![(0, [0., 1., 2.]), (100, [1., 3., 4.])],
        };
        leaf.masks = vec![mask.clone(), mask.clone()];
        leaf.retain_group(2, 8, 100., &[]);
        let m = super::super::sampled::Motion {
            anchor: [0.; 3],
            anchors: &[(0, [10., 20.]), (100, [30., 20.])],
            origin: [40., 25., 0.],
            positions: &[],
            width: Some(120.),
            widths: &[],
            scale: 80.,
            scales: &[],
            rotation: 15.,
            rotations: &[],
            opacity: 100.,
            fades: &[],
        };
        super::super::spatial::capture(&mut leaf, &m, &[mask], [200, 100], [100, 100]).ok_or(R::Mask)?;
        super::super::spatial::attach_blur(
            &mut leaf,
            &Ok(Some(crate::composition::NestedBlur { size: [100, 100], radius: vec![(0, 2.), (100, 10.)], iterations: 3, axes: 3, repeat: true })),
        );
        let w = Window {
            authored: vec![],
            warp: Some(Warp::new(vec![(0, 100.), (50, 0.)], 0, 50)?),
            scale: (1, 1),
            delay: 0,
            visible: None,
            source: Rational { num: 1, den: 1 },
            remap: true,
        };
        w.apply(&mut leaf, 5)?;
        let space = leaf.nested_spaces().first().ok_or(R::Mask)?;
        assert_eq!(space.projected, [1]);
        assert_eq!(space.blur.as_ref().ok_or(R::Effect)?.radius, [(0, 10.), (50, 2.)]);
        let mut partial = super::super::tests::child();
        partial.matte_loss.push("approximate_matte_bounds");
        super::super::spatial::attach_blur(&mut partial, &Ok(space.blur.clone()));
        assert!(partial.literal.fx_channels.contains("av_box_blur_partial_matte"));
        assert_eq!(space.motion[0], (0, [40., 25., 30., 20., 120., 80., 15.]));
        assert_eq!(space.masks[0].keys[0].1[0], [20., 8., -2., 1., 1., 3.]);
        assert_eq!(space.masks[0].edges[0], (0, [1., 3., 4.]));
        assert_eq!(leaf.local_motion()[0], (0, [8., 5., 0., 0., 80., 80., 0.]));
        Ok(())
    }
    #[test]
    fn mapping_never_rounds_a_key_or_wraps_an_offset() {
        let mut window =
            Window { authored: vec![], warp: None, scale: (3, 2), delay: 0, visible: None, source: Rational { num: 2, den: 1 }, remap: true };
        assert_eq!(window.map(1024), Ok(1536));
        assert_eq!(window.map(1025), Err(R::Timing));
        window.scale = (1, 1);
        window.delay = 12;
        assert_eq!(window.map(0), Ok(12));
        assert_eq!(window.map(i32::MAX), Err(R::Timing));
    }
}

pub(in crate::composition) fn ticks(t: Rational, clock: u32) -> Result<i32, R> {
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
    authored: Vec<(i32, f64)>,
}

impl Window {
    pub fn new(h: &LayerHeader, duration: Rational, clock: u32, partial: bool) -> Result<Self, R> {
        let unchanged = Self { authored: vec![], warp: None, visible: None, delay: 0, source: duration, remap: false, scale: (1, 1) };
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
        self.authored.clone_from(&pts);
        let warp = Warp::new(pts, start, end)?;
        let max = warp.0.iter().map(|v| v.1).fold(1., f64::max);
        self.source = Rational { num: max.ceil() as i64, den: clock.into() };
        self.warp = Some(warp);
        self.remap = true;
        Ok(self)
    }

    // Expressions run on the composition clock. An authored remap has
    // already absorbed layer start. Never shift either clock a second time.
    pub fn remap_expression(&mut self, expr: Remap, clock: u32, available: Rational, frame: u32) -> Result<(), R> {
        let (start, end) = match &self.warp {
            Some(w) => (w.0.first().ok_or(R::TimingRemap)?.0, w.0.last().ok_or(R::TimingRemap)?.0),
            None => self.visible.unwrap_or((0, ticks(self.source, clock)?)),
        };
        let freq = f64::from(clock);
        // Numeric formula tracks are compressed frame samples. Other
        // remaps must preserve every authored knot and fractional crossing.
        let sampled = match &expr {
            Remap::Ramp(keys)
                if frame > 0
                    && keys.first().is_some_and(|k| k.0 == 0)
                    && keys.last().is_some_and(|k| k.0 >= end)
                    && keys.iter().take(keys.len() - 1).all(|k| u32::try_from(k.0).is_ok_and(|t| t % frame == 0)) =>
            {
                Some(frame)
            }
            _ => None,
        };
        let pts = match expr {
            Remap::Absolute { seconds, rate } => [start, end].map(|t| (t, seconds * freq + rate * f64::from(t))).to_vec(),
            Remap::Loop { before, pingpong } => loop_points(&self.authored, start, end, before, pingpong)?,
            Remap::Ramp(keys) => keys.into_iter().map(|(t, s)| (t, s * freq)).collect(),
            Remap::Value { offset, factor, stored } => {
                let mut points = match &self.warp {
                    Some(warp) => warp.0.clone(),
                    None => vec![(start, stored.ok_or(R::TimingRemap)? * freq)],
                };
                for (_, value) in &mut points {
                    *value = *value * factor + offset * freq;
                }
                points
            }
        };
        let warp = Warp::new(pts, start, end)?;
        if warp.0.iter().any(|(_, v)| !(0.0..=f64::from(i32::MAX)).contains(v)) {
            return Err(R::TimingRemap);
        }
        let last = warp.0.iter().map(|v| v.1).fold(1., f64::max);
        let requested = Rational { num: last.ceil() as i64, den: clock.into() };
        if !super::covers(available, requested) {
            return Err(R::TimingSource);
        }
        self.source = requested;
        self.warp = Some(Warp(warp.0, sampled));
        // remap counts the original keyed property, independent of a formula.
        Ok(())
    }

    fn map(&self, t: i32) -> Result<i32, R> {
        let n = i64::from(t) * i64::from(self.scale.0);
        let d = i64::from(self.scale.1);
        if d <= 0 || n % d != 0 {
            return Err(R::Timing);
        }
        i32::try_from(n / d).ok().and_then(|t| t.checked_add(self.delay)).ok_or(R::Timing)
    }

    fn scalar_track(&self, keys: &mut Vec<(i32, f64)>) -> Result<(), R> {
        if let Some(warp) = &self.warp {
            warp.retime(keys, |a, b, f| blend(*a, *b, f), 512)?;
        } else {
            for key in keys.iter_mut() {
                key.0 = self.map(key.0)?;
            }
        }
        clip(keys, blend)
    }

    fn spatial_tracks(&self, l: &mut Layer, frame: u32) -> Result<(), R> {
        use crate::composition::masks::mix;
        for motion in std::iter::once(&mut l.literal.local_motion).chain(l.literal.spaces.iter_mut().map(|space| &mut space.motion)) {
            if let Some(warp) = &self.warp {
                warp.retime(motion, mix, 512)?;
            } else {
                for key in motion.iter_mut() {
                    key.0 = self.map(key.0)?;
                }
            }
            clip(motion, |a, b, k| mix(&a, &b, k))?;
        }
        for space in &mut l.literal.spaces {
            if let Some(blur) = &mut space.blur {
                self.scalar_track(&mut blur.radius)?;
            }
            if let Some(warp) = &self.warp {
                warp.masks(&mut space.masks, frame)?;
            } else {
                for mask in &mut space.masks {
                    for time in mask.keys.iter_mut().map(|k| &mut k.0).chain(mask.edges.iter_mut().map(|k| &mut k.0)) {
                        *time = self.map(*time)?;
                    }
                }
            }
            for mask in &mut space.masks {
                mask.trim()?;
            }
        }
        Ok(())
    }

    pub fn apply(&self, l: &mut Layer, frame: u32) -> Result<(), R> {
        if !l.literal.spaces.is_empty() && self.spatial_tracks(l, frame).is_err() {
            super::spatial::fallback(l);
        }
        // Only the already collected descendants cross this boundary.
        // The AV instance's own keys are on the destination clock.
        for (base, keys) in l.literal.local_opacity.iter_mut().map(|(v, k)| (v, k)).chain(l.literal.groups.iter_mut().map(|(_, _, v, k)| (v, k))) {
            self.scalar_track(keys)?;
            if let Some(first) = keys.first() {
                *base = first.1;
            }
        }
        let text_shadow = match &mut l.content {
            crate::composition::Content::Text { shadow, .. } => shadow.as_mut(),
            _ => None,
        };
        for shadow in text_shadow.into_iter().chain(l.literal.vector_shadow.as_mut()) {
            let bases = [&mut shadow.opacity, &mut shadow.direction, &mut shadow.distance, &mut shadow.softness];
            for (keys, base) in shadow.motion.iter_mut().zip(bases) {
                self.scalar_track(keys)?;
                if let Some((_, value)) = keys.first() {
                    *base = *value;
                }
            }
        }
        if let Some(warp) = &self.warp {
            warp.apply(l, frame)?;
        } else if self.delay != 0 || self.scale.0 != self.scale.1 {
            for t in l
                .keys
                .iter_mut()
                .chain(&mut l.literal.width_keys)
                .chain(&mut l.literal.grid_shear)
                .chain(&mut l.opacities)
                .chain(&mut l.rotations)
                .chain(l.literal.characters.iter_mut().flatten().flatten())
                .map(|k| &mut k.0)
                .chain(l.positions.iter_mut().map(|k| &mut k.0))
                .chain(l.masks.iter_mut().flat_map(|m| m.keys.iter_mut().map(|k| &mut k.0).chain(m.edges.iter_mut().map(|k| &mut k.0))))
            {
                *t = self.map(*t)?;
            }
        }
        for track in l.literal.characters.iter_mut().flatten() {
            clip(track, blend)?;
        }
        clip(&mut l.keys, blend)?;
        clip(&mut l.literal.width_keys, blend)?;
        clip(&mut l.literal.grid_shear, blend)?;
        if let Some(k) = l.literal.width_keys.first() {
            l.literal.width = Some(k.1);
        }
        clip(&mut l.rotations, blend)?;
        clip(&mut l.opacities, blend)?;
        clip(&mut l.positions, point)?;
        for mask in &mut l.masks {
            mask.trim()?;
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
struct Warp(Vec<(i32, f64)>, Option<u32>);

fn sample<T: Clone>(keys: &[(i32, T)], at: f64, interp: impl Fn(&T, &T, f64) -> T) -> Result<T, R> {
    let i = keys.partition_point(|v| f64::from(v.0) < at);
    if i == 0 {
        return keys.first().map(|p| p.1.clone()).ok_or(R::TimingRemap);
    }
    let (a, x) = &keys[i - 1];
    let Some((b, y)) = keys.get(i) else { return Ok(x.clone()) };
    Ok(interp(x, y, (at - f64::from(*a)) / (f64::from(*b) - f64::from(*a))))
}
// Rebuild a finite cycle or ping-pong track over the visible interval.
// Keep the last original key intact. Sample both sides of cyclic seams on
// adjacent ticks so a discontinuity never becomes a full linear ramp.
fn loop_points(keys: &[(i32, f64)], start: i32, end: i32, before: bool, pingpong: bool) -> Result<Vec<(i32, f64)>, R> {
    if keys.len() < 2 || keys.len() > 512 || start >= end || keys.windows(2).any(|k| k[0].0 >= k[1].0) {
        return Err(R::TimingRemap);
    }
    let first = i64::from(keys.first().ok_or(R::TimingRemap)?.0);
    let last = i64::from(keys.last().ok_or(R::TimingRemap)?.0);
    let period = last - first;
    let lo = i64::from(start);
    let hi = i64::from(end);
    let left = if before { (lo - first).div_euclid(period).min(0) } else { 0 };
    let right = if before { 0 } else { (hi - first).div_euclid(period).max(0) };
    if right - left > 512 {
        return Err(R::TimingRemap);
    }
    let mut times = std::collections::BTreeSet::from([lo, hi]);
    for n in left..=right {
        let reverse = pingpong && n % 2 != 0;
        for &(t, _) in keys {
            let delay = i64::from(t) - first;
            let at = first + n * period + if reverse { period - delay } else { delay };
            if (lo..=hi).contains(&at) {
                times.insert(at);
            }
            if !pingpong && (delay == 0 || delay == period) {
                for tick in [at - 1, at + 1] {
                    if (lo..=hi).contains(&tick) {
                        times.insert(tick);
                    }
                }
            }
        }
        if times.len() > 512 {
            return Err(R::TimingRemap);
        }
    }
    times
        .into_iter()
        .map(|t| {
            let source = if (before && t < first) || (!before && t > last) {
                let phase = (t - first).rem_euclid(period);
                if pingpong && (t - first).div_euclid(period) % 2 != 0 { last - phase } else { first + phase }
            } else {
                t
            };
            let value = sample(keys, source as f64, |a, b, f| blend(*a, *b, f))?;
            Ok((i32::try_from(t).map_err(|_| R::TimingRemap)?, value))
        })
        .collect()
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
        Ok(Self(keys, None))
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
                    // Inverting a linear clock can put an integral crossing
                    // a few ulps below the tick. Do not spend a second key
                    // on that rounding error, but bracket real sub-tick cuts.
                    let tolerance = 8. * f64::EPSILON * f64::from(b).abs().max(1.);
                    if (at - at.round()).abs() <= tolerance {
                        ticks.push(at.round() as i32);
                    } else {
                        ticks.extend([at.floor() as i32, at.ceil() as i32]);
                    }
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
    fn frame_grid(&self, limit: usize) -> Result<Vec<i32>, R> {
        let step = i64::from(self.1.filter(|s| *s > 0).ok_or(R::TimingRemap)?);
        let start = self.0.first().ok_or(R::TimingRemap)?.0;
        let end = self.0.last().ok_or(R::TimingRemap)?.0;
        if start < 0 || end <= start || limit < 2 {
            return Err(R::TimingRemap);
        }
        let mut times = vec![start];
        let mut t = (i64::from(start) / step + 1) * step;
        while t < i64::from(end) {
            if times.len() >= limit - 1 {
                return Err(R::TimingRemap);
            }
            times.push(t as i32);
            t += step;
        }
        times.push(end);
        Ok(times)
    }
    fn retime<T: Clone>(&self, keys: &mut Vec<(i32, T)>, lerp: impl Fn(&T, &T, f64) -> T, limit: usize) -> Result<(), R> {
        if keys.len() < 2 {
            return Ok(());
        }
        let times = match self.breaks(&keys.iter().map(|v| v.0).collect::<Vec<_>>()) {
            Ok(times) if times.len() <= limit => times,
            Ok(_) | Err(R::TimingRemap) => self.frame_grid(limit)?,
            Err(e) => return Err(e),
        };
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
    fn apply(&self, l: &mut Layer, frame: u32) -> Result<(), R> {
        for curve in [&mut l.keys, &mut l.literal.width_keys, &mut l.literal.grid_shear, &mut l.rotations, &mut l.opacities] {
            self.retime(curve, |a, b, f| blend(*a, *b, f), 512)?;
        }
        for track in l.literal.characters.iter_mut().flatten() {
            if track.len() > 1 {
                self.retime(track, |a, b, f| blend(*a, *b, f), 512)?;
            }
        }
        self.retime(&mut l.positions, |a, b, f| point(*a, *b, f), 512)?;
        self.masks(&mut l.masks, frame)?;
        // A remapped preview receiver has only approximate local coordinates.
        // A shape-only stack has no ink anchor. Accept its projected clock
        // only when subtraction demonstrably survives the remap.
        if l.literal.fx_channels.contains("vector_rect_approximate")
            && l.matte_loss.contains(&"matte_geometry_projected")
            && !l.matte_loss.contains(&"matte_ink_anchor_resolved")
        {
            if !l.literal.fx_channels.contains("vector_rect_measured")
                || l.matte_loss.contains(&"matte_nested_ink_bounds")
                || l.omitted_matte()
                || !super::super::matte::continuous_subtraction(&l.masks)
            {
                return Err(R::Mask);
            }
            l.literal.fx_channels.insert("matte_remap_overlap_verified");
        }
        Ok(())
    }
    fn masks(&self, masks: &mut [crate::composition::masks::Mask], frame: u32) -> Result<(), R> {
        // The renderer samples opacity at geometry key times. Retiming
        // independently can miss a flash on an otherwise stationary path.
        // Both clocks must also take the same fallback at fractional turns.
        let mut total = 0;
        for mask in masks.iter_mut() {
            let n = mask.keys.first().ok_or(R::Mask)?.1.len();
            if !(2..=512).contains(&n) || mask.keys.iter().any(|(_, v)| v.len() != n) {
                return Err(R::Mask);
            }
            if mask.keys.len() > 1 || mask.edges.len() > 1 {
                self.mask_motion(mask, frame, 512.min(8192 / n))?;
            }
            total += n * mask.keys.len();
            if total > 32768 {
                return Err(R::Mask);
            }
        }
        // Dense nested mattes share one serialized vertex budget. Only
        // loosen geometry precision under pressure, never edge opacity.
        if total > 8192 {
            let mut budget = 8192usize;
            for mask in masks {
                simplify(&mut mask.keys, &mut mask.edges, 0.01);
                budget = budget.checked_sub(mask.keys.len() * mask.keys[0].1.len()).ok_or(R::Mask)?;
            }
        }
        Ok(())
    }
    fn mask_motion(&self, mask: &mut crate::composition::masks::Mask, frame: u32, limit: usize) -> Result<(), R> {
        use crate::composition::masks::mix;
        let mut knots = mask.keys.iter().map(|k| k.0).chain(mask.edges.iter().map(|k| k.0)).collect::<Vec<_>>();
        knots.sort_unstable();
        knots.dedup();
        let times = match self.breaks(&knots) {
            Ok(times) if times.len() <= limit => times,
            _ => Warp(self.0.clone(), self.1.or(Some(frame))).frame_grid(limit)?,
        };
        let mut keys = Vec::with_capacity(times.len());
        let mut edges = Vec::with_capacity(times.len());
        for tick in times {
            let at = self.source(tick)?;
            let vertices = sample(&mask.keys, at, |a, b, f| a.iter().zip(b).map(|(x, y)| mix(x, y, f)).collect())?;
            let edge = if mask.edges.is_empty() { [mask.opacity, mask.feather, mask.expansion] } else { sample(&mask.edges, at, mix)? };
            keys.push((tick, vertices));
            edges.push((tick, edge));
        }
        compact_motion(&mut keys, &mut edges);
        mask.keys = keys;
        mask.edges = edges;
        Ok(())
    }
}

// Preserve the common opacity/geometry clock. Check every discarded sample
// against the final chord, so small errors cannot accumulate over long holds.
pub(in crate::composition) fn compact_motion(keys: &mut Vec<(i32, Vec<[f64; 6]>)>, edges: &mut Vec<(i32, [f64; 3])>) {
    simplify(keys, edges, 0.001)
}
fn simplify(keys: &mut Vec<(i32, Vec<[f64; 6]>)>, edges: &mut Vec<(i32, [f64; 3])>, precision: f64) {
    if keys.len() < 3 || !keys.iter().map(|p| p.0).eq(edges.iter().map(|p| p.0)) {
        return;
    }
    let mut keep = vec![false; keys.len()];
    let mut todo = vec![(0, keys.len() - 1)];
    let mut budget = 1_000_000usize;
    while let Some((a, b)) = todo.pop() {
        keep[a] = true;
        keep[b] = true;
        let span = f64::from(keys[b].0) - f64::from(keys[a].0);
        if span <= 0. {
            return;
        }
        let mut worst = 1.;
        let mut split = None;
        for i in a + 1..b {
            let n = keys[i].1.len();
            if n != keys[a].1.len() || n != keys[b].1.len() || budget < n * 6 + 3 {
                return;
            }
            budget -= n * 6 + 3;
            let f = (f64::from(keys[i].0) - f64::from(keys[a].0)) / span;
            let components = |j: usize| keys[j].1.iter().flatten().chain(edges[j].1.iter());
            for (k, ((&x, &y), &z)) in components(a).zip(components(b)).zip(components(i)).enumerate() {
                let tolerance = if k == n * 6 { 1e-8 } else { precision };
                let error = (blend(x, y, f) - z).abs() / tolerance;
                if !error.is_finite() {
                    return;
                }
                if error > worst {
                    worst = error;
                    split = Some(i);
                }
            }
        }
        if let Some(i) = split {
            todo.extend([(a, i), (i, b)]);
        }
    }
    let mut flags = keep.iter();
    keys.retain(|_| flags.next() == Some(&true));
    let mut flags = keep.iter();
    edges.retain(|_| flags.next() == Some(&true));
}

#[cfg(test)]
mod warp_tests {
    #[test]
    fn integral_crossings_use_one_tick_but_subticks_keep_both() -> Result<(), R> {
        let warp = Warp::new(vec![(0, 0.), (4500, 4500.)], 0, 4500)?;
        let times = (0..=450).map(|t| t * 10).collect::<Vec<_>>();
        assert_eq!(warp.breaks(&times)?, times);
        let fast = Warp::new(vec![(0, 0.), (100, 200.)], 0, 100)?;
        assert_eq!(fast.breaks(&[31])?, [0, 15, 16, 100]);
        Ok(())
    }

    #[test]
    fn dense_matte_retimes_static_edges_and_reverse_opacity_on_one_clock() -> Result<(), R> {
        let mut mask = crate::composition::masks::Mask {
            mode: "intersect",
            inverted: false,
            opacity: 0.7,
            feather: 2.,
            expansion: 1.,
            keys: (0..=450).map(|t| (t * 10, vec![[f64::from(t % 2); 6]; 4])).collect(),
            edges: vec![],
        };
        let warp = Warp::new(vec![(0, 4500.), (4500, 0.)], 0, 4500)?;
        warp.masks(std::slice::from_mut(&mut mask), 10)?;
        assert_eq!(mask.keys.len(), 451);
        assert_eq!(mask.edges[29], (290, [0.7, 2., 1.]));
        mask.keys.truncate(1);
        mask.edges = vec![(0, [0.; 3]), (200, [1., 0., 0.]), (400, [0.; 3])];
        warp.masks(std::slice::from_mut(&mut mask), 10)?;
        assert_eq!(mask.keys.iter().map(|k| k.0).collect::<Vec<_>>(), [0, 4100, 4300, 4500]);
        assert_eq!(mask.sample_edges(4300).0, 1.);
        Ok(())
    }

    #[test]
    fn shared_vertex_budget_compacts_redundant_subpixel_jitter() -> Result<(), R> {
        let mask = crate::composition::masks::Mask {
            mode: "subtract",
            inverted: false,
            opacity: 1.,
            feather: 0.,
            expansion: 0.,
            keys: (0..=450).map(|t| (t * 10, vec![[f64::from(t % 2) * 0.004; 6]; 4])).collect(),
            edges: vec![],
        };
        let warp = Warp::new(vec![(0, 0.), (4500, 4500.)], 0, 4500)?;
        let mut masks = vec![mask; 5];
        warp.masks(&mut masks, 10)?;
        assert!(masks.iter().all(|m| m.keys.len() == 2 && m.edges.len() == 2));
        Ok(())
    }
    #[test]
    fn dense_matte_preserves_both_turns_and_opacity_flashes() {
        let mut keys = (0..=450).map(|i| (i, vec![[f64::from(i.min(450 - i)); 6]; 4])).collect();
        let mut edges = (0..=450).map(|i| (i, [f64::from(i != 120), 0., 0.])).collect();
        compact_motion(&mut keys, &mut edges);
        assert_eq!(keys.iter().map(|v| v.0).collect::<Vec<_>>(), [0, 119, 120, 121, 225, 450]);
        assert!(edges.iter().map(|v| v.0).eq(keys.iter().map(|v| v.0)));
    }
    use super::*;
    #[test]
    fn dense_numeric_warp_samples_every_frame_without_exceeding_the_budget() -> Result<(), R> {
        let mut window = Window {
            warp: None,
            visible: Some((7, 44999)),
            delay: 0,
            source: Rational { num: 450, den: 1 },
            scale: (1, 1),
            remap: false,
            authored: vec![],
        };
        let track = (0..=450).map(|i| (i * 100, f64::from(i) * 0.998)).collect();
        window.remap_expression(Remap::Ramp(track), 100, Rational { num: 450, den: 1 }, 100)?;
        let warp = window.warp.ok_or(R::TimingRemap)?;
        let base = (0..=450).map(|i| (i * 100, f64::from(i % 2))).collect::<Vec<_>>();
        let mut keys = base.clone();
        warp.retime(&mut keys, |x, y, f| blend(*x, *y, f), 512)?;
        assert_eq!(keys.len(), 451);
        assert_eq!(keys.first().map(|k| k.0), Some(7));
        assert_eq!(keys.last().map(|k| k.0), Some(44999));
        for (i, &(t, v)) in keys[1..450].iter().enumerate() {
            assert_eq!(t, ((i + 1) * 100) as i32);
            let source = warp.source(t)? / 100.;
            let expected = 1. - (source % 2. - 1.).abs();
            assert!((v - expected).abs() < 1e-8);
        }
        let mut untouched = base.clone();
        assert_eq!(warp.retime(&mut untouched, |x, y, f| blend(*x, *y, f), 256), Err(R::TimingRemap));
        assert_eq!(untouched, base);
        let strict = Warp(warp.0, None);
        assert_eq!(strict.retime(&mut untouched, |x, y, f| blend(*x, *y, f), 512), Err(R::TimingRemap));
        assert_eq!(untouched, base);
        Ok(())
    }
    #[test]
    fn loops_preserve_knots_and_first_boundary_without_interpolating_seams() -> Result<(), R> {
        let keys = [(100, 0.), (150, 80.), (200, 100.)];
        for (expr, samples) in [
            ("loopOut()", [(100, 0.), (150, 80.), (200, 100.), (250, 80.), (300, 0.)]),
            ("loopIn('cycle',0)", [(0, 0.), (50, 80.), (100, 0.), (150, 80.), (250, 100.)]),
            ("loopOut(\"pingpong\")", [(100, 0.), (150, 80.), (200, 100.), (250, 80.), (300, 0.)]),
            ("loopIn('pingpong')", [(0, 100.), (50, 80.), (100, 0.), (150, 80.), (250, 100.)]),
        ] {
            let mut window = Window {
                visible: None,
                delay: 0,
                source: Rational { num: 1, den: 1 },
                remap: true,
                scale: (1, 1),
                warp: Some(Warp::new(keys.to_vec(), 0, 350)?),
                authored: keys.to_vec(),
            };
            window.remap_expression(Remap::parse(expr, 100, None).ok_or(R::TimingRemap)?, 100, Rational { num: 1, den: 1 }, 4)?;
            let w = window.warp.ok_or(R::TimingRemap)?;
            for (at, expected) in samples {
                assert_eq!(w.source(at)?, expected);
            }
            if expr == "loopOut()" {
                assert!((w.source(201)? - 1.6).abs() < 1e-8);
                assert!((w.source(299)? - 99.6).abs() < 1e-8);
            }
        }
        for bad in ["loopOut('offset')", "loopIn(,0)", "loopOut('cycle',3)", "loopIn('pingpong');x()", "loopOutDuration()"] {
            assert!(Remap::parse(bad, 100, None).is_none());
        }
        assert!(loop_points(&keys, 0, i32::MAX, false, false).is_err());
        assert!(loop_points(&keys[..1], 0, 100, false, true).is_err());
        Ok(())
    }

    #[test]
    fn numeric_remaps_retime_authored_motion_without_double_delay() -> Result<(), R> {
        let span = Rational { num: 5, den: 1 };
        let base = Window {
            authored: vec![],
            visible: Some((50, 250)),
            delay: 50,
            source: Rational { num: 2, den: 1 },
            remap: false,
            scale: (1, 1),
            warp: None,
        };
        for (expr, want) in [
            ("time*2", [100., 300., 500.]),
            ("linear(time,1,2,4,0)", [400., 200., 0.]),
            ("1.25", [125., 125., 125.]),
            ("3-time", [250., 150., 50.]),
            ("value + 0.5", [150., 150., 150.]),
        ] {
            let mut w = base.clone();
            w.remap_expression(Remap::parse(expr, 100, Some(1.)).ok_or(R::TimingRemap)?, 100, span, 4)?;
            let warp = w.warp.as_ref().ok_or(R::TimingRemap)?;
            assert_eq!([warp.source(50)?, warp.source(150)?, warp.source(250)?], want);
            assert!(!w.remap);
            let mut keys = vec![(0, 0.), (500, 100.)];
            warp.retime(&mut keys, |x, y, f| blend(*x, *y, f), 512)?;
            assert_eq!(keys.first(), Some(&(50, want[0] / 5.)));
            assert_eq!(keys.last(), Some(&(250, want[2] / 5.)));
        }
        let mut full = base.clone();
        full.visible = None;
        full.delay = 0;
        full.remap = true;
        full.warp = Some(Warp::new(vec![(0, 0.), (400, 200.)], 0, 400)?);
        full.remap_expression(Remap::parse("time", 100, None).ok_or(R::TimingRemap)?, 100, span, 4)?;
        assert_eq!(full.warp.ok_or(R::TimingRemap)?.0, [(0, 0.), (400, 400.)]);
        let mut w = base;
        w.remap = true;
        w.warp = Some(Warp::new(vec![(50, 0.), (100, 140.), (250, 0.)], 50, 250)?);
        w.remap_expression(Remap::parse("value + 0.5", 100, None).ok_or(R::TimingRemap)?, 100, span, 4)?;
        let expected = vec![(50, 50.), (100, 190.), (250, 50.)];
        assert_eq!(w.warp.as_ref().ok_or(R::TimingRemap)?.0, expected);
        for invalid in ["time * 3", "value - 1", "-time"] {
            assert!(w.remap_expression(Remap::parse(invalid, 100, None).ok_or(R::TimingRemap)?, 100, span, 4).is_err());
            assert_eq!(w.warp.as_ref().ok_or(R::TimingRemap)?.0, expected);
        }
        for invalid in ["time*time", "value/0", "time; run()", "foo(time)", "linear(time,0,1,value,2)", "value--1", "linear(time,0,1,0,2);eval()"] {
            assert!(Remap::parse(invalid, 100, None).is_none());
        }
        Ok(())
    }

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
