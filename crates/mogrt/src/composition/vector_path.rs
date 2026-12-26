//! Static Bezier group transforms in partial projection. AEP §3.9,
//! original cases 456–461: scale and opacity are percentages, angles degrees.
use super::{ContourKeys, R};

// An un-stroked filled shape closes along a straight edge. Discard only
// the two unused handles, never the handles of the authored segments.
pub(super) fn close_fill(s: &craft_aep::ShapePath) -> Result<craft_aep::ShapePath, R> {
    if !s.open || s.closed_flag != 1 || !(3..=512).contains(&s.vertex_count()) || !s.points.len().is_multiple_of(3) {
        return Err(R::Mask);
    }
    let mut closed = s.clone();
    let n = closed.points.len();
    closed.open = false;
    closed.points[n - 1] = closed.points[0];
    closed.points[n - 2] = closed.points[n - 3];
    Ok(closed)
}

// The rasterizer accepts filled loops. A static straight butt stroke
// has an exact rectangular outline, with no extra edge between endpoints.
pub(super) fn butt_line(s: &craft_aep::ShapePath, width: f64) -> Result<craft_aep::ShapePath, R> {
    if !s.open || s.closed_flag != 1 || s.points.len() != 6 || !(0.001..=1000.).contains(&width) {
        return Err(R::Mask);
    }
    let v = s.vertices((1., 1.));
    if v[0].out_handle != v[0].position || v[1].in_handle != v[1].position {
        return Err(R::Mask);
    }
    let [x, y] = v[0].position;
    let [r, b] = v[1].position;
    let len = (r - x).hypot(b - y);
    if !len.is_finite() || len < 1e-6 {
        return Err(R::Mask);
    }
    let (u, t) = ((y - b) * width / (2. * len), (r - x) * width / (2. * len));
    let corners = [[x + u, y + t], [r + u, b + t], [r - u, b - t], [x - u, y - t]].map(|p| p.map(|c| c as f32));
    let points = (0..4).flat_map(|i| [corners[i], corners[i], corners[(i + 1) % 4]]).collect();
    Ok(craft_aep::ShapePath { bbox: [0., 0., 1., 1.], closed_flag: 1, open: false, points })
}

#[test]
fn open_geometry_does_not_stroke_the_closing_edge() -> Result<(), R> {
    let mut line = craft_aep::ShapePath {
        bbox: [0., 0., 20., 10.],
        closed_flag: 1,
        open: true,
        points: vec![[0., 0.], [0., 0.], [1., 0.], [1., 0.], [1., 1.], [0., 1.]],
    };
    assert!(close_fill(&line).is_err());
    let p = butt_line(&line, 4.)?.vertices((1., 1.));
    assert_eq!(p[0].position, [0., 2.]);
    assert_eq!(p[2].position, [20., -2.]);
    line.points.extend([[1., 1.], [0.5, 1.], [0., 0.5]]);
    let q = close_fill(&line)?.vertices((1., 1.));
    assert_eq!(q[0].in_handle, q[0].position);
    assert_eq!(q[2].out_handle, q[2].position);
    assert!(butt_line(&line, 4.).is_err());
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) struct Step {
    pub pivot: [f64; 2],
    pub scale: [f64; 2],
    pub degrees: f64,
    pub opacity: f64,
}

impl Step {
    pub fn identity(pivot: [f64; 2]) -> Self {
        Self { pivot, scale: [100.; 2], degrees: 0., opacity: 1. }
    }

    pub fn active(self) -> bool {
        self.scale != [100.; 2] || self.degrees != 0. || self.opacity != 1.
    }
}

// Positions already include the cumulative translation minus each anchor.
// Rotate and scale around each translated pivot, from child to ancestor.
// Relative in/out handles only receive the linear part.
pub(super) fn project(keys: &mut ContourKeys, chain: &[Step], width: f64) -> Result<([f64; 2], f64, f64), R> {
    let mut stroke = width;
    let mut opacity = 1.;
    for step in chain.iter().rev() {
        let [sx, sy] = step.scale.map(|k| k / 100.);
        if sx == 0. || sy == 0. || (width > 0. && sx.abs() != sy.abs()) {
            // A single width cannot represent direction-dependent strokes.
            return Err(R::Transform);
        }
        stroke *= sx.abs();
        opacity *= step.opacity;
        let (sin, cos) = step.degrees.to_radians().sin_cos();
        for (_, points) in &mut *keys {
            for point in points {
                for i in [0, 2, 4] {
                    let [x, y] = if i == 0 { step.pivot } else { [0.; 2] };
                    let (u, v) = ((point[i] - x) * sx, (point[i + 1] - y) * sy);
                    point[i] = x + cos * u - sin * v;
                    point[i + 1] = y + sin * u + cos * v;
                }
            }
        }
    }
    if !(0.0..=1000.).contains(&stroke) || !(0.0..=1.).contains(&opacity) {
        return Err(R::Transform);
    }
    let mut extent = [0f64; 2];
    for (_, points) in keys {
        let mut lo = [f64::INFINITY; 2];
        let mut hi = [f64::NEG_INFINITY; 2];
        for p in points {
            for i in 0..2 {
                for v in [p[i], p[i] + p[i + 2], p[i] + p[i + 4]] {
                    if !v.is_finite() || v.abs() > 32768. {
                        return Err(R::Mask);
                    }
                    lo[i] = lo[i].min(v);
                    hi[i] = hi[i].max(v);
                }
            }
        }
        for i in 0..2 {
            extent[i] = extent[i].max((hi[i] - lo[i] + stroke) * 0.5);
        }
    }
    Ok((super::outline_carrier(extent), stroke, opacity))
}

#[test]
fn nested_rotated_path_preserves_relative_handles_and_stroke_scale() -> Result<(), R> {
    let mut keys =
        vec![(0, vec![[13., 25., 1., 0., 0., 2.], [10., 22., 0., 0., 0., 0.]]), (20, vec![[14., 25., 1., 0., 0., 2.], [11., 22., 0., 0., 0., 0.]])];
    let outer = Step { degrees: 90., ..Step::identity([10., 20.]) };
    let inner = Step { scale: [-200., 200.], opacity: 0.4, ..Step::identity([12., 24.]) };
    let (_, width, alpha) = project(&mut keys, &[outer, inner], 3.)?;
    assert_eq!((width, alpha), (6., 0.4));
    for (a, b) in keys[0].1[0].iter().zip([4., 20., 0., -2., -4., 0.]) {
        assert!((a - b).abs() < 1e-9);
    }
    assert!((keys[1].1[0][1] - 18.).abs() < 1e-9);
    assert!(project(&mut keys, &[Step { scale: [50., 80.], ..outer }], 2.).is_err());
    assert!(project(&mut keys, &[Step { scale: [10000.; 2], ..inner }; 4], 0.).is_err());
    Ok(())
}
