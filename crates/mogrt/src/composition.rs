//! Decode the native subset of an embedded AEP. Local evidence: T1 (shadow),
//! T3 (text), T4 (rectangle with uniform scale). See README for limitations.
mod bindings;
pub use bindings::{PanelPathIssue, panel_path_issues, published_point};
mod character;
mod controllers;
mod motion_links;
pub use motion_links::{MotionLink, MotionTarget, motion_links};
mod switch_bindings;
pub use switch_bindings::{SwitchBinding, switch_bindings};
mod curves;
mod dependent;
mod error;
mod text_tracks;
pub use error::{DecodeError, Reason};
pub use text_tracks::{
    graphic_tracks, panel_summary, text_projection_details, text_projection_summary, text_styles, text_tracks, verified_text_targets,
};
mod formula;
mod geometry;
mod graph;
pub use graph::{NestedBlur, NestedSpace};
mod layers;
mod literal;
pub mod masks;
mod matte;
mod metrics;
use metrics::measure_text;
pub use metrics::{graphic_tracks_with_metrics, graphic_tracks_with_switches};

use crate::{IssueCode, Kind, Project, ReadReport, Role, Value};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Channel {
    Text,
    Color,
    Opacity,
    Only,
    Rotation,
    LayerOpacity,
    ShadowDistance,
    ShadowSoftness,
    CheckboxSource {
        effect: usize,
    },
    /// Partial projection. Address a published color property by exact effect slot and parameter.
    FillSource {
        effect: usize,
        parameter: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Target {
    pub composition: u32,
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
    frame_units: u32,
    key_time: Option<(u64, u64)>,
}

impl Composition {
    /// Exact package seconds per source key unit (numerator, denominator).
    /// Use this for presentation. The raw timescale remains the AEP clock.
    pub fn key_time_ratio(&self) -> (u64, u64) {
        self.key_time.unwrap_or((1, self.timescale.into()))
    }
    /// Duration of one root picture, in the same presentation clock as
    /// the recovered keyframes. Never derive picture rate from clip length.
    pub fn frame_time_ratio(&self) -> Option<(u64, u64)> {
        let (n, d) = self.key_time_ratio();
        let n = n.checked_mul(u64::from(self.frame_units))?;
        (n > 0 && d > 0).then_some((n, d))
    }
}
#[derive(Debug)]
#[non_exhaustive]
pub struct Layer {
    pub masks: Vec<masks::Mask>,
    matte_loss: Vec<&'static str>,
    literal: literal::Inspection,
    pub composition: u32,
    pub alignment: u32,
    pub positions: Vec<(i32, [f64; 2])>,
    pub rotations: Vec<(i32, f64)>,
    pub opacities: Vec<(i32, f64)>,
    pub id: u32,
    pub position: [f64; 2],
    pub opacity: f64,
    pub rotation: f64,
    pub scale: f64,
    /// Uniform linear scale as (time units, percent).
    pub keys: Vec<(i32, f64)>,
    pub content: Content,
}
impl Layer {
    /// Bounded source categories and blocking conditions for omitted track mattes.
    /// No asset labels, identifiers or expression text are included.
    pub fn matte_omissions(&self) -> &[&'static str] {
        &self.matte_loss
    }
    pub fn omitted_matte(&self) -> bool {
        self.literal.skipped_matte
    }
    pub fn omitted_animation(&self) -> bool {
        self.literal.skipped_animation
    }
    /// Independent X scale in percent when the projected axes differ.
    pub fn horizontal_scale(&self) -> Option<f64> {
        self.literal.width
    }
    pub fn horizontal_keys(&self) -> &[(i32, f64)] {
        &self.literal.width_keys
    }
    /// Partial projection retained authored motion instead of executing a parent expression.
    pub fn omitted_parent_expression(&self) -> bool {
        self.literal.skipped_parent_expression
    }
    /// Source units, inclusive start and exclusive end.
    pub fn visible_time_range(&self) -> Option<(i32, i32)> {
        self.literal.visible_time_range
    }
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
    /// Partial native projection in composition ticks, ordered as opacity (%),
    /// direction (degrees), distance and softness (layer pixels).
    pub motion: [Vec<(i32, f64)>; 4],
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
    decode_detailed(report).map_err(|e| e.stage)
}

/// Preserve the first specific reason for falling back to an external renderer.
pub fn decode_detailed(report: &ReadReport) -> Result<Composition, DecodeError> {
    use Reason as R;
    let source = &report.template;
    if source.kind != Kind::AfterEffects {
        return Err(R::Author.into());
    }
    if report.omitted != 0 {
        return Err(R::Diagnostics.into());
    }
    for i in &report.issues {
        let reason = match i.code {
            IssueCode::MissingMetadata if i.field.as_deref() == Some("capParams") && crate::definition::legacy(&source.api_version) => continue,
            IssueCode::ExternalFont
            | IssueCode::LegacyVersion
            | IssueCode::UnknownField
            | IssueCode::UnknownMember
            | IssueCode::EffectDependency
            | IssueCode::OrderUnverified
            | IssueCode::FlagConflict
            | IssueCode::MissingPreview
            | IssueCode::LocaleFallback => continue,
            IssueCode::UnknownVersion => R::Version,
            IssueCode::UnknownControl => R::Control,
            IssueCode::MissingProject => R::MissingProject,
            IssueCode::AmbiguousProject => R::AmbiguousProject,
            IssueCode::UnsupportedPayload => R::Payload,
            IssueCode::UnsupportedFont | IssueCode::AmbiguousFont => R::Font,
            _ => R::Metadata,
        };
        return Err(reason.into());
    }
    let Some(Project::Aep { bytes, .. }) = &source.project else { return Err(R::ProjectBytes.into()) };
    if bytes.len() > 16 << 20 {
        return Err(R::ProjectLimit.into());
    }
    let file = craft_aep::parse_with_limits(bytes, craft_aep::Limits { max_depth: 48, max_chunks: 100_000 }).map_err(|_| R::ProjectBytes)?;
    let project = craft_aep::Project::new(&file).ok_or(R::ProjectBytes)?;
    let (id, comps) = graph::index(&project, source).ok_or(R::Root)?;
    let comp = comps.get(&id).ok_or(R::Root)?;
    let h = comp.header().ok_or(R::Root)?;
    let frame = source.frame.as_ref().ok_or(R::Metadata)?;
    let duration = source.duration.as_ref().ok_or(R::Metadata)?;
    let ratio = comp.duration_ratio().ok_or(R::Root)?;
    if u32::from(h.width) != frame.width
        || u32::from(h.height) != frame.height
        || h.time_base.timescale == 0
        || h.pixel_aspect.num != h.pixel_aspect.den
    {
        return Err(R::Geometry.into());
    }
    let (duration, key_time) = graph::playback(&h, ratio, duration, frame.fps.as_ref())?;
    let root = project.all_items().into_iter().find(|i| i.id() == Some(id) && i.comp().is_some()).ok_or(R::Root)?;
    let controls = bindings::read(root.chunk(), source, false)?.links;
    let layers = graph::flatten(&project, &comps, id, graph::Scope { duration, path: None, dependent: false, shape_group: None })?;
    if layers.is_empty() {
        return Err(R::Empty.into());
    }
    for item in &source.items {
        let Role::Editable { default, .. } = &item.role else { continue };
        let target = controls.get(&item.id).ok_or(R::Target)?;
        let layer = layers.iter().find(|l| l.id == target.layer && l.composition == target.composition).ok_or(R::Target)?;
        if matches!(default, Value::Slider { .. })
            && match target.channel {
                Channel::Rotation => layer.rotations.is_empty() && layer.literal.rotation.is_none(),
                Channel::LayerOpacity => layer.opacities.is_empty() && layer.literal.opacity.is_none(),
                _ => false,
            }
        {
            continue;
        }
        let Content::Text { shadow, .. } = &layer.content else { return Err(R::Channel.into()) };
        match (target.channel, default) {
            (Channel::Text, Value::Text(_)) => {}
            (Channel::Color, Value::Rgba(_))
            | (Channel::ShadowDistance | Channel::ShadowSoftness, Value::Slider { .. })
            | (Channel::Only, Value::Checkbox(_))
            | (Channel::Opacity, Value::Slider { min: Some(0.), max: Some(100.), .. })
                if shadow.is_some() => {}
            _ => return Err(R::Channel.into()),
        }
    }
    Ok(Composition { layers, controls, timescale: h.time_base.timescale, frame_units: h.time_base.frame_duration, key_time })
}

impl Layer {
    /// Projection and timing status codes, without any source data.
    pub fn projected_channels(&self) -> Vec<&'static str> {
        self.literal.projected_channels()
    }
    /// Omitted animation categories, without any source data.
    pub fn omitted_channels(&self) -> Vec<&'static str> {
        self.literal.omitted_channels()
    }
}
