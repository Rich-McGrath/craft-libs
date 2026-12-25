//! Translation of craft-aep's typed masks. Text and shape coordinates
//! use the containing composition as the untransformed layer canvas.
use super::Reason;
use craft_aep::{CompHeader, Interpolation, Layer, MaskMode, ShapePath, ValueSource};

#[derive(Debug)]
pub struct Mask {
    pub mode: &'static str,
    pub inverted: bool,
    pub opacity: f64,
    pub feather: f64,
    pub expansion: f64,
    /// Layer-time units, vertices with relative incoming and outgoing tangents.
    pub keys: Vec<(i32, Vec<[f64; 6]>)>,
}

fn vertices(shape: &ShapePath, canvas: (f64, f64)) -> Option<Vec<[f64; 6]>> {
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

pub(super) fn read(layer: Layer<'_, '_>, comp: &CompHeader) -> Result<(Vec<Mask>, usize), Reason> {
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
            || [m.feather.source, m.expansion.source, m.opacity_percent.source]
                .iter()
                .any(|s| !matches!(s, ValueSource::Stored | ValueSource::Default))
            || !(1..=256).contains(&atom.path_shapes.len())
        {
            return Err(Reason::Mask);
        }
        let path = atom.path.ok_or(Reason::Mask)?;
        let mut times = Vec::new();
        if m.path_animated {
            let list = path.keys().ok_or(Reason::Mask)?;
            if list.len() != atom.path_shapes.len() {
                return Err(Reason::Mask);
            }
            for k in list.keyframes() {
                let t = k.time_units().ok_or(Reason::Mask)?;
                if t < 0
                    || times.last().is_some_and(|last| *last >= t)
                    || k.interpolation_in() != Some(Interpolation::Linear)
                    || k.interpolation_out() != Some(Interpolation::Linear)
                {
                    return Err(Reason::Mask);
                }
                times.push(t);
            }
            curves += 1;
        } else {
            times.push(0);
        }
        if times.len() != atom.path_shapes.len() {
            return Err(Reason::Mask);
        }
        let mut keys = vec![];
        let mut count = None;
        for (t, s) in times.into_iter().zip(atom.path_shapes) {
            let s = s.ok_or(Reason::Mask)?;
            budget = budget.checked_sub(s.vertex_count()).ok_or(Reason::Mask)?;
            if count.replace(s.vertex_count()).is_some_and(|n| n != s.vertex_count()) {
                return Err(Reason::Mask);
            }
            keys.push((t, vertices(&s, (comp.width.into(), comp.height.into())).ok_or(Reason::Mask)?));
        }
        masks.push(Mask {
            mode,
            opacity,
            feather: m.feather.value[0],
            expansion: m.expansion.value,
            inverted: m.inverted.ok_or(Reason::Mask)?,
            keys,
        });
    }
    Ok((masks, curves))
}

#[cfg(test)]
mod tests {
    use super::*;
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
