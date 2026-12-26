//! Translation of craft-aep's typed masks. Text and shape coordinates
//! use the containing composition as the untransformed layer canvas.
use super::Reason;
use craft_aep::{CompHeader, Interpolation, Layer, MaskMode, ShapePath, ValueSource};

#[derive(Clone, Debug, PartialEq)]
pub struct Mask {
    pub mode: &'static str,
    pub inverted: bool,
    pub opacity: f64,
    pub feather: f64,
    pub expansion: f64,
    /// Layer-time units, vertices with relative incoming and outgoing tangents.
    pub keys: Vec<(i32, Vec<[f64; 6]>)>,
    /// Same clock as keys. Each sample stores opacity (0 to 1), uniform
    /// feather and signed expansion in layer pixels. Empty for static edges.
    pub edges: Vec<(i32, [f64; 3])>,
}
type Path = Vec<[f64; 6]>;
type Curve = Vec<(i32, f64)>;

pub(super) fn interpolate<T: Clone>(keys: &[(i32, T)], time: i32, mix: impl Fn(&T, &T, f64) -> T) -> Option<T> {
    let i = keys.partition_point(|k| k.0 < time);
    let (a, x) = keys.get(i.saturating_sub(1))?;
    let Some((b, y)) = keys.get(i) else { return Some(x.clone()) };
    if *b == time || i == 0 {
        return Some(y.clone());
    }
    Some(mix(x, y, (f64::from(time) - f64::from(*a)) / (f64::from(*b) - f64::from(*a))))
}

pub(super) fn mix<const N: usize>(x: &[f64; N], y: &[f64; N], u: f64) -> [f64; N] {
    std::array::from_fn(|i| x[i] + (y[i] - x[i]) * u)
}

impl Mask {
    /// Opacity as a fraction, uniform feather and signed expansion in layer pixels.
    pub fn sample_edges(&self, time: i32) -> (f64, f64, f64) {
        let [o, f, e] = interpolate(&self.edges, time, mix).unwrap_or([self.opacity, self.feather, self.expansion]);
        (o, f, e)
    }

    /// Merge edge and geometry keys so the native renderer can interpolate all channels
    /// on one clock. A trim through a segment needs an interpolated leading key.
    fn merge(&mut self, curves: [Curve; 3], budget: &mut usize) -> Result<(), Reason> {
        let mut times: Vec<_> = self.keys.iter().map(|k| k.0).chain(curves.iter().flatten().map(|k| k.0)).collect();
        times.sort_unstable();
        times.dedup();
        if times.len() > 512 {
            return Err(Reason::Mask);
        }
        let n = self.keys.first().ok_or(Reason::Mask)?.1.len();
        *budget = budget.checked_sub(times.len() * n).ok_or(Reason::Mask)?;
        if curves.iter().all(Vec::is_empty) {
            return Ok(());
        }
        let mut out = Vec::with_capacity(times.len());
        for t in times {
            let path = interpolate(&self.keys, t, |a, b, u| a.iter().zip(b).map(|(x, y)| mix(x, y, u)).collect()).ok_or(Reason::Mask)?;
            out.push((t, path));
            let base = [self.opacity, self.feather, self.expansion];
            self.edges.push((t, std::array::from_fn(|i| interpolate(&curves[i], t, |a, b, u| a + (b - a) * u).unwrap_or(base[i]))));
        }
        self.keys = out;
        Ok(())
    }
    pub(super) fn trim(&mut self) -> Result<(), Reason> {
        fn clip<T: Clone>(keys: &mut Vec<(i32, T)>, blend: impl Fn(&T, &T, f64) -> T) -> Result<(), Reason> {
            let n = keys.partition_point(|k| k.0 < 0);
            if n > 0 {
                let first = interpolate(keys, 0, blend).ok_or(Reason::Mask)?;
                keys.drain(..n);
                if keys.first().is_none_or(|k| k.0 > 0) {
                    keys.insert(0, (0, first));
                }
            }
            Ok(())
        }
        clip(&mut self.keys, |a, b, u| a.iter().zip(b).map(|(x, y)| mix(x, y, u)).collect())?;
        clip(&mut self.edges, mix)
    }
}

fn edge(
    group: &craft_aep::PropGroup<'_, '_>,
    source: ValueSource,
    name: &str,
    clock: u32,
    convert: impl Fn(&[f64]) -> Option<f64>,
) -> Result<Curve, Reason> {
    if source == ValueSource::Unreadable {
        return Err(Reason::Mask);
    }
    if source != ValueSource::Keyframed {
        return Ok(vec![]);
    }
    let Some(craft_aep::PropNode::Property(p)) = group.get(name) else { return Err(Reason::Mask) };
    if p.time_scale() != Some(clock) || clock == 0 {
        return Err(Reason::TimingClock);
    }
    super::curves::keys(p, convert).ok_or(Reason::Mask)
}

enum Segment {
    Linear,
    Hold,
    Eased(super::curves::Ease),
}

fn segment(a: craft_aep::Keyframe<'_>, b: craft_aep::Keyframe<'_>) -> Option<Segment> {
    if a.interpolation_out()? == Interpolation::Hold {
        return Some(Segment::Hold);
    }
    let out = if a.interpolation_out()? == Interpolation::Bezier {
        let k = a.ease()?;
        Some((k.out_speed, k.out_influence))
    } else {
        None
    };
    let incoming = if b.interpolation_in()? == Interpolation::Bezier {
        let k = b.ease()?;
        Some((k.in_speed, k.in_influence))
    } else {
        None
    };
    if out.is_none() && incoming.is_none() { Some(Segment::Linear) } else { super::curves::Ease::contour(out, incoming).map(Segment::Eased) }
}

fn path_times(path: craft_aep::Property<'_, '_>, clock: u32, count: usize) -> Result<Vec<(i32, Segment)>, Reason> {
    if path.time_scale() != Some(clock) || clock == 0 {
        return Err(Reason::TimingClock);
    }
    let list = path.keys().ok_or(Reason::Mask)?;
    if list.len() != count {
        return Err(Reason::Mask);
    }
    let mut times = Vec::new();
    let mut previous = None;
    for k in list.keyframes() {
        let t = k.time_units().ok_or(Reason::Mask)?;
        if t < 0
            || times.last().is_some_and(|(last, _)| *last >= t)
            || !matches!(k.interpolation_in(), Some(Interpolation::Linear | Interpolation::Hold | Interpolation::Bezier))
            || !matches!(k.interpolation_out(), Some(Interpolation::Linear | Interpolation::Hold | Interpolation::Bezier))
        {
            return Err(Reason::Mask);
        }
        let incoming = match previous {
            Some(a) => segment(a, k).ok_or(Reason::Mask)?,
            None => Segment::Linear,
        };
        times.push((t, incoming));
        previous = Some(k);
    }
    Ok(times)
}

fn append_path(keys: &mut Vec<(i32, Path)>, next: (i32, Path), incoming: Segment, delay: i32, frame: u32, budget: usize) -> Result<(), Reason> {
    let cap = 512.min(budget.checked_div(next.1.len()).ok_or(Reason::Mask)?);
    let remaining = cap.checked_sub(keys.len() + 1).ok_or(Reason::Mask)?;
    if let Some((last, prev)) = keys.last() {
        if prev.len() != next.1.len() || next.0 <= *last {
            return Err(Reason::Mask);
        }
        match incoming {
            Segment::Hold if next.0 - last > 1 => {
                if remaining == 0 {
                    return Err(Reason::Mask);
                }
                keys.push((next.0 - 1, prev.clone()));
            }
            Segment::Eased(curve) => {
                // Sample on composition frame boundaries. Return to layer time
                // before merging edge tracks, including the trim at time zero.
                let a = (last.checked_add(delay).ok_or(Reason::TimingClock)?, prev.clone());
                let b = (next.0.checked_add(delay).ok_or(Reason::TimingClock)?, next.1.clone());
                let mut extra = Vec::new();
                super::layers::sample_contour(&a, &b, frame, curve, remaining, &mut extra).ok_or(Reason::Mask)?;
                keys.extend(extra.into_iter().map(|(t, p)| (t - delay, p)));
            }
            _ => {}
        }
    }
    keys.push(next);
    Ok(())
}

pub(super) fn vertices(shape: &ShapePath, canvas: (f64, f64)) -> Option<Vec<[f64; 6]>> {
    if shape.open || shape.closed_flag != 1 || !(2..=512).contains(&shape.vertex_count()) || !shape.points.len().is_multiple_of(3) {
        return None;
    }
    shape
        .vertices(canvas)
        .into_iter()
        .map(|v| {
            let [x, y] = v.position;
            let [a, b] = v.in_tangent();
            let [c, d] = v.out_tangent();
            let p = [x, y, a, b, c, d];
            p.iter().all(|f| f.abs() <= 100_000.).then_some(p)
        })
        .collect()
}

pub(super) fn read(layer: Layer<'_, '_>, comp: &CompHeader, delay: i32) -> Result<(Vec<Mask>, usize), Reason> {
    let atoms = layer.mask_atoms();
    if atoms.len() > 16 {
        return Err(Reason::Mask);
    }
    let mut masks = Vec::new();
    let mut curves = 0;
    let mut budget = 8192usize;
    for atom in atoms {
        let m = atom.mask;
        let mode = match m.mode {
            Some(MaskMode::None) => {
                curves += usize::from(m.path_animated);
                continue;
            }
            Some(MaskMode::Add) => "add",
            Some(MaskMode::Subtract) => "subtract",
            Some(MaskMode::Intersect) => "intersect",
            _ => return Err(Reason::Mask),
        };
        let opacity = m.opacity_percent.value / 100.;
        if !(0.0..=1.).contains(&opacity)
            || m.feather.value[0] != m.feather.value[1]
            || !(0.0..=4096.).contains(&m.feather.value[0])
            || !(-4096.0..=4096.).contains(&m.expansion.value)
            || !(1..=256).contains(&atom.path_shapes.len())
        {
            return Err(Reason::Mask);
        }
        let path = atom.path.ok_or(Reason::Mask)?;
        let clock = comp.time_base.timescale;
        let channels = [
            edge(&atom.atom, m.opacity_percent.source, "ADBE Mask Opacity", clock, |v| v.first().copied().filter(|x| (0.0..=1.).contains(x)))?,
            edge(&atom.atom, m.feather.source, "ADBE Mask Feather", clock, |v| {
                v.first().copied().filter(|x| Some(x) == v.get(1) && (0.0..=4096.).contains(x))
            })?,
            edge(&atom.atom, m.expansion.source, "ADBE Mask Offset", clock, |v| v.first().copied().filter(|x| x.abs() <= 4096.))?,
        ];
        curves += channels.iter().filter(|c| !c.is_empty()).count();
        let times = if m.path_animated {
            curves += 1;
            path_times(path, clock, atom.path_shapes.len())?
        } else {
            vec![(0, Segment::Linear)]
        };
        if times.len() != atom.path_shapes.len() {
            return Err(Reason::Mask);
        }
        let mut keys: Vec<(i32, Path)> = vec![];
        for ((t, incoming), s) in times.into_iter().zip(atom.path_shapes) {
            let s = s.ok_or(Reason::Mask)?;
            let points = vertices(&s, (comp.width.into(), comp.height.into())).ok_or(Reason::Mask)?;
            append_path(&mut keys, (t, points), incoming, delay, comp.time_base.frame_duration, budget)?;
        }
        let mut mask = Mask {
            edges: vec![],
            mode,
            opacity,
            feather: m.feather.value[0],
            expansion: m.expansion.value,
            inverted: m.inverted.ok_or(Reason::Mask)?,
            keys,
        };
        mask.merge(channels, &mut budget)?;
        if delay != 0 {
            for time in mask.keys.iter_mut().map(|k| &mut k.0).chain(mask.edges.iter_mut().map(|k| &mut k.0)) {
                *time = time.checked_add(delay).ok_or(Reason::TimingClock)?;
            }
            mask.trim()?;
        }
        masks.push(mask);
    }
    Ok((masks, curves))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mask_ease_samples_trim_and_preserves_hold_boundary() -> Result<(), Reason> {
        let mut keys = vec![(0, vec![[0.; 6]; 2])];
        let curve = || super::super::curves::Ease::contour(Some((0., 1. / 3.)), Some((0., 1. / 3.))).ok_or(Reason::Mask);
        let end = (16, vec![[100.; 6]; 2]);
        assert!(append_path(&mut keys, end.clone(), Segment::Eased(curve()?), -4, 8, 6).is_err());
        assert_eq!(keys.len(), 1);
        append_path(&mut keys, end, Segment::Eased(curve()?), -4, 8, 12)?;
        append_path(&mut keys, (20, vec![[0.; 6]; 2]), Segment::Hold, -4, 8, 12)?;
        assert_eq!(keys.iter().map(|k| k.0).collect::<Vec<_>>(), [0, 4, 12, 16, 19, 20]);
        assert!((keys[1].1[0][0] - 15.625).abs() < 1e-6);
        assert_eq!(keys[4].1, keys[3].1);
        Ok(())
    }
    #[test]
    fn edges_and_vertices_share_clock_after_trim() -> Result<(), Reason> {
        let mut m = Mask {
            mode: "add",
            inverted: false,
            opacity: 1.,
            feather: 0.,
            expansion: 0.,
            keys: vec![(0, vec![[0.; 6]; 2]), (100, vec![[100.; 6]; 2])],
            edges: vec![],
        };
        let tracks = [vec![(0, 0.), (100, 1.)], vec![(0, 10.), (50, 20.)], vec![(0, -4.), (100, 4.)]];
        let mut budget = 5;
        assert_eq!(m.merge(tracks.clone(), &mut budget), Err(Reason::Mask));
        budget = 6;
        m.merge(tracks, &mut budget)?;
        assert_eq!(budget, 0);
        assert_eq!(m.keys[1], (50, vec![[50.; 6]; 2]));
        for (t, _) in &mut m.keys {
            *t -= 25;
        }
        for (t, _) in &mut m.edges {
            *t -= 25;
        }
        m.trim()?;
        assert_eq!(m.keys[0], (0, vec![[25.; 6]; 2]));
        assert_eq!(m.sample_edges(0), (0.25, 15., -2.));
        assert_eq!(m.sample_edges(50), (0.75, 20., 2.));
        Ok(())
    }
    #[test]
    fn curved_relative_handles_and_bad_topology() {
        let mut shape = ShapePath {
            bbox: [0., 0., 1., 1.],
            closed_flag: 1,
            open: false,
            points: vec![[0., 0.], [0.5, 0.], [1., 0.5], [1., 1.], [0.5, 1.], [0., 0.25]],
        };
        let read = |s: &ShapePath| vertices(s, (80., 40.));
        assert_eq!(read(&shape), Some(vec![[0., 0., 0., 10., 40., 0.], [80., 40., 0., -20., -40., 0.]]));
        shape.open = true;
        assert!(read(&shape).is_none());
        shape.open = false;
        shape.points[0][0] = f32::NAN;
        assert!(read(&shape).is_none());
        shape.points.remove(0);
        assert!(read(&shape).is_none());
    }
}
