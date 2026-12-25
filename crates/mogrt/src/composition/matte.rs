//! Project rectangular alpha track mattes into the receiving layer's
//! local space. Only partial text projection permits missing mattes.
use super::{Content, Layer, Reason, graph, layers, masks::Mask};
use craft_aep::{Comp, CompHeader, LayerType, MatteMode, Project, Rational, ValueSource};

pub(super) fn apply<'f, 'a>(
    p: &Project<'f, 'a>,
    comp: &Comp<'f, 'a>,
    layer: craft_aep::Layer<'f, 'a>,
    h: &CompHeader,
    duration: Rational,
    out: &mut [Layer],
) -> Result<(), Reason> {
    let matte = layer.track_matte().ok_or(Reason::Matte)?;
    let mut previous = None;
    let mut selected = None;
    let id = layer.header().ok_or(Reason::LayerHeader)?.id;
    for candidate in comp.layers().take(128) {
        let k = candidate.header().ok_or(Reason::LayerHeader)?.id;
        if k == id && matte.layer.is_none() {
            selected = previous;
            break;
        }
        if matte.layer == Some(k) && k != id {
            selected = Some(candidate);
        }
        previous = Some(candidate);
    }
    let rect = selected.and_then(|v| Rectangle::read(p, v, h, duration, matte.mode));
    for l in out {
        if let Some(mask) = rect.as_ref().and_then(|r| r.project(l, h, duration)) {
            l.masks.push(mask);
        } else {
            l.literal.skipped_matte = true;
        }
    }
    Ok(())
}

type XY = [f64; 2];
struct Rectangle {
    center: XY,
    size: XY,
    scale: XY,
    rotation: f64,
    opacity: f64,
    inverted: bool,
    position: XY,
    positions: Vec<(i32, XY)>,
    rotations: Vec<(i32, f64)>,
    opacities: Vec<(i32, f64)>,
    scales: Vec<(i32, XY)>,
}

fn turn([x, y]: XY, degrees: f64) -> XY {
    let (s, c) = degrees.to_radians().sin_cos();
    [x * c - y * s, x * s + y * c]
}
fn sample<T: Copy>(curve: &[(i32, T)], fallback: T, time: i32, lerp: impl Fn(T, T, f64) -> T) -> T {
    let i = curve.partition_point(|v| v.0 < time);
    match (curve.get(..i).and_then(|v| v.last()), curve.get(i)) {
        (None, None) => fallback,
        (Some(k), None) | (None, Some(k)) => k.1,
        (Some((a, x)), Some((b, y))) => lerp(*x, *y, (f64::from(time) - f64::from(*a)) / (f64::from(*b) - f64::from(*a))),
    }
}
fn pair(a: XY, b: XY, f: f64) -> XY {
    [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f]
}

impl Rectangle {
    fn read<'f, 'a>(p: &Project<'f, 'a>, l: craft_aep::Layer<'f, 'a>, h: &CompHeader, duration: Rational, mode: MatteMode) -> Option<Self> {
        let inverted = match mode {
            MatteMode::Alpha => false,
            MatteMode::AlphaInverted => true,
            _ => return None,
        };
        let info = l.header()?;
        if info.parent_id.is_some()
            || info.is_three_d()
            || info.is_null_object()
            || info.is_adjustment()
            || info.is_guide()
            || info.start.num != 0
            || info.in_relative.num != 0
            || !graph::covers(info.out_relative, duration)
            || info.stretch_den == 0
            || u32::try_from(info.stretch).ok() != Some(info.stretch_den)
            || !l.effects().is_empty()
            || l.track_matte().is_some()
            || !l.mask_atoms().is_empty()
        {
            return None;
        }
        let tr = l.transform(h.width.into(), h.height.into())?;
        if !matches!(tr.anchor_fraction.source, ValueSource::Default | ValueSource::Stored)
            || [tr.position.source, tr.rotation_degrees.source, tr.scale_percent.source, tr.opacity_percent.source].contains(&ValueSource::Unreadable)
        {
            return None;
        }
        let scales = layers::linear_keys(l, tr.scale_percent.source, "ADBE Scale", |v| {
            let xy = [*v.first()?, *v.get(1)?];
            xy.iter().all(|x| x.abs() <= 10.).then_some(xy)
        })?;
        let rotations = layers::linear_keys(l, tr.rotation_degrees.source, "ADBE Rotate Z", |v| v.first().copied())?;
        let mut opacities =
            layers::linear_keys(l, tr.opacity_percent.source, "ADBE Opacity", |v| v.first().copied().filter(|x| (0.0..=1.).contains(x)))?;
        let positions = layers::linear_keys(l, tr.position.source, "ADBE Position", |v| Some([*v.first()?, *v.get(1)?]))?;
        let scan = super::literal::scan(l, false, false, false, h)?;
        if scan.animated != [positions.len(), scales.len(), rotations.len(), opacities.len()].iter().filter(|n| **n > 0).count() {
            return None;
        }
        let (size, center, alpha) = match info.layer_type {
            LayerType::Shape if tr.anchor_fraction.source == ValueSource::Default => {
                let Content::Rectangle { size, fill, width, .. } = layers::rectangle(&l)? else { return None };
                if width != 0. {
                    return None;
                }
                (size, [0., 0.], fill[3])
            }
            LayerType::Av => {
                let (w, h) = p.layer_source_size(&l)?;
                let size = [f64::from(w), f64::from(h)];
                let a = tr.anchor_px(size[0], size[1]);
                (size, [size[0] * 0.5 - a[0], size[1] * 0.5 - a[1]], p.layer_source(&l)?.footage()?.solid_argb?[0])
            }
            _ => return None,
        };
        if !(0.0..=1.).contains(&alpha) {
            return None;
        }
        for (_, v) in &mut opacities {
            *v *= f64::from(alpha);
        }
        let opacity = f64::from(alpha) * tr.opacity_percent.value / 100.;
        if !(0.0..=1.).contains(&opacity) {
            return None;
        }
        Some(Self {
            center,
            size,
            scale: [tr.scale_percent.value[0] / 100., tr.scale_percent.value[1] / 100.],
            rotation: tr.rotation_degrees.value,
            position: [tr.position.value[0], tr.position.value[1]],
            positions,
            scales,
            rotations,
            opacities,
            opacity,
            inverted,
        })
    }
    fn project(&self, l: &Layer, h: &CompHeader, duration: Rational) -> Option<Mask> {
        if l.masks.len() >= 16 {
            return None;
        }
        let mut times = vec![0];
        if !self.rotations.is_empty() || !l.rotations.is_empty() || !l.keys.is_empty() || !l.horizontal_keys().is_empty() {
            let step = usize::try_from(h.time_base.frame_duration).ok()?;
            let end = i32::try_from((i128::from(duration.num) * i128::from(h.time_base.timescale)).checked_div(i128::from(duration.den))?).ok()?;
            if step == 0 || end <= 0 || end as usize / step >= 512 {
                return None;
            }
            times.extend((0..end).step_by(step));
            times.push(end);
        }
        for curve in [&self.rotations[..], &self.opacities[..], &l.rotations[..], &l.keys[..], l.horizontal_keys()] {
            times.extend(curve.iter().map(|v| v.0));
        }
        for curve in [&self.scales, &self.positions, &l.positions] {
            times.extend(curve.iter().map(|v| v.0));
        }
        times.sort_unstable();
        times.dedup();
        if times.len() > 512 {
            return None;
        }
        let mut keys = vec![];
        let mut edges = vec![];
        for t in times {
            let v = |a: f64, b: f64, f| a + (b - a) * f;
            let sy = sample(&l.keys, l.scale, t, v) / 100.;
            let sx = l.horizontal_scale().map_or(sy, |w| sample(l.horizontal_keys(), w, t, v) / 100.);
            let angle = sample(&l.rotations, l.rotation, t, v);
            let origin = sample(&l.positions, l.position, t, pair);
            let pos = sample(&self.positions, self.position, t, pair);
            let vertices = self.vertices(origin, pos, [sx, sy], angle, t)?;
            if !self.opacities.is_empty() {
                let alpha = sample(&self.opacities, self.opacity, t, v);
                edges.push((t, [alpha, 0., 0.]));
            }
            keys.push((t, vertices));
        }
        Some(Mask {
            edges,
            keys,
            opacity: self.opacity,
            inverted: false,
            mode: if self.inverted { "subtract" } else { "intersect" },
            feather: 0.,
            expansion: 0.,
        })
    }
    fn vertices(&self, origin: XY, pos: XY, [sx, sy]: XY, angle: f64, t: i32) -> Option<Vec<[f64; 6]>> {
        let scale = sample(&self.scales, self.scale, t, pair);
        let rotation = sample(&self.rotations, self.rotation, t, |a, b, f| a + (b - a) * f);
        let mut points = vec![];
        for (u, v) in [(-0.5, -0.5), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)] {
            let a = turn([(self.center[0] + self.size[0] * u) * scale[0], (self.center[1] + self.size[1] * v) * scale[1]], rotation);
            let b = turn([a[0] + pos[0] - origin[0], a[1] + pos[1] - origin[1]], -angle);
            let (x, y) = (b[0] / sx, b[1] / sy);
            if !(x.abs() <= 100_000. && y.abs() <= 100_000.) {
                return None;
            }
            points.push([x, y, 0., 0., 0., 0.]);
        }
        Some(points)
    }
}
#[test]
fn matte_corners_follow_relative_position_and_scale() {
    let rect = Rectangle {
        center: [0., 0.],
        size: [100., 60.],
        scale: [1., 1.],
        rotation: 0.,
        opacity: 1.,
        inverted: false,
        position: [0., 0.],
        positions: vec![],
        rotations: vec![],
        scales: vec![],
        opacities: vec![],
    };
    let pts = rect.vertices([50., 20.], [100., 50.], [2., 3.], 0., 0);
    assert!(pts.is_some_and(|p| p[0][..2] == [0., 0.] && p[2][..2] == [50., 20.]));
    assert!(rect.vertices([0.; 2], [0.; 2], [0., 1.], 0., 0).is_none());
    let moving = Rectangle { scales: vec![(0, [1., 1.]), (100, [3., -3.])], rotations: vec![(0, 0.), (100, 180.)], ..rect };
    let pts = moving.vertices([0.; 2], [0.; 2], [1.; 2], 0., 50);
    assert!(pts.is_some_and(|v| (v[0][0] + 30.).abs() < 1e-6 && (v[0][1] + 100.).abs() < 1e-6));
}
