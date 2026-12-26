//! Optional, import-scoped point-text measurements supplied by the host.
use super::{Composition, ReadReport};
use std::cell::RefCell;

type Bounds = [f64; 4];
type Measure = fn(&str, &str, f64, u32) -> Option<Bounds>;
type Cache = std::collections::HashMap<(String, String, u64, u32), Option<Bounds>>;
thread_local! {
    static ACTIVE:RefCell<Option<(Measure,Cache)>>=const{RefCell::new(None)};
}
struct Restore(Option<(Measure, Cache)>);
impl Drop for Restore {
    fn drop(&mut self) {
        ACTIVE.set(self.0.take());
    }
}

/// Recover partial layers using the host's text shaper. The callback takes
/// text, face, size and alignment (0 left, 1 center, 2 right), and returns
/// [left, top, width, height] in unscaled baseline-relative layer pixels.
/// Only active for this synchronous call, including all nested matte paths.
pub fn graphic_tracks_with_metrics(report: &ReadReport, measure: Measure) -> Option<Composition> {
    let _guard = Restore(ACTIVE.replace(Some((measure, Cache::new()))));
    super::graphic_tracks(report)
}

pub(super) fn measure_text(l: craft_aep::Layer<'_, '_>) -> Option<Bounds> {
    use craft_aep::Justification;
    let f = ACTIVE.with_borrow(|a| a.as_ref().map(|v| v.0))?;
    // Partial projections may only have the stored, pre-expression string.
    // Its measured bounds estimate the default layout, never a live text result.
    if l.text_document_count() != 1 {
        return None;
    }
    let d = l.text_document()?;
    if d.text_box.is_some() || d.style_runs.len() != 1 || d.paragraphs.len() != 1 || d.text.len() > 1024 || !(0.1..=2000.).contains(&d.font_size) {
        return None;
    }
    let align = match d.paragraphs.first()?.justification {
        Justification::Left => 0,
        Justification::Center => 1,
        Justification::Right => 2,
        _ => return None,
    };
    let key = (d.text, d.font?, d.font_size.to_bits(), align);
    if let Some(hit) = ACTIVE.with_borrow(|a| a.as_ref()?.1.get(&key).copied()) {
        return hit;
    }
    if ACTIVE.with_borrow(|a| a.as_ref().is_none_or(|v| v.1.len() >= 64)) {
        return None;
    }
    let b = f(&key.0, &key.1, d.font_size, align).filter(|b| b[2] > 0. && b[3] > 0. && b.iter().all(|x| x.abs() <= 100_000.));
    ACTIVE.with_borrow_mut(|a| {
        if let Some((_, cache)) = a {
            cache.insert(key, b);
        }
    });
    b
}

impl super::Layer {
    /// Relative uniform scale at 2^((i-8)/4) times the stored ink width.
    /// Only available for bounded single-line width expressions.
    pub fn width_response(&self) -> Option<[f64; 17]> {
        self.literal.width_response
    }
}

type Switches = std::collections::HashMap<(u32, u32, usize), String>;
thread_local! {
    static SWITCHES:RefCell<Option<Switches>>=const{RefCell::new(None)};
}
struct RestoreSwitches(Option<Switches>);
impl Drop for RestoreSwitches {
    fn drop(&mut self) {
        SWITCHES.set(self.0.take());
    }
}
pub(super) fn switch_id(key: (u32, u32, usize)) -> Option<String> {
    SWITCHES.with_borrow(|s| s.as_ref()?.get(&key).cloned())
}
/// Opt in to isolated binary opacity gates. Callers must apply all returned
/// visibility conditions in addition to the projected layer opacity.
pub fn graphic_tracks_with_switches(report: &ReadReport, measure: Measure) -> Option<Composition> {
    let source = &report.template;
    let super::Project::Aep { bytes, .. } = source.project.as_ref()? else { return None };
    if bytes.len() > 16 << 20 {
        return None;
    }
    let file = craft_aep::parse_with_limits(bytes, super::text_tracks::LIMITS).ok()?;
    let project = craft_aep::Project::new(&file)?;
    let mut ids = Switches::new();
    for (id, target) in super::text_tracks::linked(&project, source, false).unwrap_or_default() {
        if let super::Channel::CheckboxSource { effect } = target.channel {
            ids.insert((target.composition, target.layer, effect), id);
        }
    }
    let _scope = RestoreSwitches(SWITCHES.replace(Some(ids)));
    graphic_tracks_with_metrics(report, measure)
}
impl super::Layer {
    /// Every pair is a published checkbox ID and its required state.
    pub fn visibility_conditions(&self) -> &[(String, bool)] {
        &self.literal.switches
    }
}
