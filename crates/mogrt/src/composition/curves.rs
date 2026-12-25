//! Bounded transform key projection.
use craft_aep::{Interpolation,Property};
pub(super) fn keys<T>(p:Property<'_, '_>,convert:impl Fn(&[f64])->Option<T>)->Option<Vec<(i32,T)>>{
    let list = p.keys()?;
    if list.len() > 512 || list.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    let mut last = -1;
    for k in list.keyframes() {
        let t = k.time_units()?;
        let values = k.value()?;
        if t <= last
            || values.iter().any(|v| !v.is_finite() || v.abs() > 100_000.)
            || k.interpolation_in()? != Interpolation::Linear
            || k.interpolation_out()? != Interpolation::Linear
        {
            return None;
        }
        out.push((t, convert(&values)?));
        last = t;
    }
    (out.len() == list.len()).then_some(out)
}
