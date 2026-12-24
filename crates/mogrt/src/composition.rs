//! Decode the native subset of an embedded AEP. Local evidence: T1 (shadow),
//! T3 (text), T4 (rectangle with uniform scale). See README for limitations.
mod bindings;
mod layers;

use crate::{IssueCode, Kind, Project, ReadReport, Role, Value};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Channel {
    Text,
    Color,
    Opacity,
    Only,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Target {
    pub layer: u32,
    pub channel: Channel,
}

#[derive(Debug)]
#[non_exhaustive]
pub struct Composition {
    /// Front to back.
    pub layers: Vec<Layer>,
    pub controls: HashMap<String, Target>,
    pub timescale: u32,
}
#[derive(Debug)]
#[non_exhaustive]
pub struct Layer {
    pub id: u32,
    pub position: [f64; 2],
    pub opacity: f64,
    pub rotation: f64,
    pub scale: f64,
    /// Uniform linear scale as (time units, percent).
    pub keys: Vec<(i32, f64)>,
    pub content: Content,
}
#[derive(Debug)]
#[non_exhaustive]
pub enum Content {
    Text { value: String, face: String, size: f64, fill: [f32; 4], shadow: Option<Shadow> },
    Rectangle { size: [f64; 2], fill: [f32; 4], stroke: [f32; 4], width: f64 },
}
#[derive(Debug)]
#[non_exhaustive]
pub struct Shadow {
    pub color: [f32; 4],
    pub opacity: f64,
    pub only: bool,
    pub direction: f64,
    pub distance: f64,
    pub softness: f64,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
#[non_exhaustive]
pub enum Unsupported {
    Metadata,
    Project,
    Composition,
    Layer,
    Binding,
}

/// No file resolution, expression evaluation or plug-in loading. Reject the
/// whole placement if even one layer or an exposed control is unresolved.
pub fn decode(report: &ReadReport) -> Result<Composition, Unsupported> {
    use Unsupported as U;
    let source = &report.template;
    if source.kind != Kind::AfterEffects
        || report.omitted != 0
        || report.issues.iter().any(|i| {
            !matches!(
                i.code,
                IssueCode::ExternalFont
                    | IssueCode::EffectDependency
                    | IssueCode::OrderUnverified
                    | IssueCode::FlagConflict
                    | IssueCode::MissingPreview
                    | IssueCode::LocaleFallback
            )
        })
    {
        return Err(U::Metadata);
    }
    let Some(Project::Aep { bytes, .. }) = &source.project else { return Err(U::Project) };
    if bytes.len() > 16 << 20 {
        return Err(U::Project);
    }
    let file = craft_aep::parse_with_limits(bytes, craft_aep::Limits { max_depth: 48, max_chunks: 100_000 }).map_err(|_| U::Project)?;
    let project = craft_aep::Project::new(&file).ok_or(U::Project)?;
    let mut comps = project.all_items().into_iter().filter_map(|it| Some((it.id()?, it.comp()?)));
    let (id, comp) = comps.next().ok_or(U::Composition)?;
    let h = comp.header().ok_or(U::Composition)?;
    let frame = source.frame.as_ref().ok_or(U::Metadata)?;
    let duration = source.duration.as_ref().ok_or(U::Metadata)?;
    let ratio = comp.duration_ratio().ok_or(U::Composition)?;
    if comps.next().is_some()
        || u32::from(h.width) != frame.width
        || u32::from(h.height) != frame.height
        || h.time_base.timescale == 0
        || h.pixel_aspect.num != h.pixel_aspect.den
        || ratio.den <= 0
        || i128::from(ratio.num) * i128::from(duration.denominator) != i128::from(ratio.den) * i128::from(duration.numerator)
    {
        return Err(U::Composition);
    }
    let controls = bindings::read(&file, source, id).ok_or(U::Binding)?;
    let mut ids = HashSet::new();
    let mut layers = Vec::new();
    for layer in comp.layers() {
        if layers.len() >= 32 {
            return Err(U::Layer);
        }
        let l = layers::convert(&project, layer, &h, ratio).ok_or(U::Layer)?;
        if !ids.insert(l.id) {
            return Err(U::Layer);
        }
        layers.push(l);
    }
    if layers.is_empty() {
        return Err(U::Layer);
    }
    for item in &source.items {
        let Role::Editable { default, .. } = &item.role else { continue };
        let target = controls.get(&item.id).ok_or(U::Binding)?;
        let layer = layers.iter().find(|l| l.id == target.layer).ok_or(U::Binding)?;
        let Content::Text { shadow, .. } = &layer.content else { return Err(U::Binding) };
        match (target.channel, default) {
            (Channel::Text, Value::Text(_)) => {}
            (Channel::Color, Value::Rgba(_))
            | (Channel::Only, Value::Checkbox(_))
            | (Channel::Opacity, Value::Slider { min: Some(0.), max: Some(100.), .. })
                if shadow.is_some() => {}
            _ => return Err(U::Binding),
        }
    }
    Ok(Composition { layers, controls, timescale: h.time_base.timescale })
}
