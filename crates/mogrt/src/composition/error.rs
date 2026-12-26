use super::Unsupported;

/// First blocking condition encountered during strict native placement.
/// Contains no source labels, identifiers, file paths or expression text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct DecodeError {
    pub stage: Unsupported,
    pub reason: Reason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Reason {
    Author,
    Diagnostics,
    Version,
    Control,
    Metadata,
    MissingProject,
    AmbiguousProject,
    Payload,
    Font,
    ProjectBytes,
    ProjectLimit,
    Root,
    Geometry,
    Duration,
    DurationWorkArea,
    DurationClock,
    DurationFrames,
    Panel,
    PanelMissing,
    PanelId,
    PanelConflict,
    PanelPath,
    PanelTarget,
    PanelType,
    Target,
    Channel,
    Graph,
    LayerHeader,
    LayerLimit,
    LayerType,
    Mask,
    ContourTopology,
    ContourExtent,
    ContourOpenStroke,
    ContourStrokeLine,
    ContourVertices,
    ContourTransform,
    ContourKeyBudget,
    Matte,
    Timing,
    TimingClock,
    TimingStretch,
    TimingWindow,
    TimingRemap,
    TimingSource,
    Composite,
    Layer3D,
    LayerBlend,
    Adjustment,
    NullLayer,
    ParentMissing,
    ParentCycle,
    ParentTransform,
    ParentTranslation,
    ParentRotation,
    ParentProjection,
    ParentChannels,
    Parent3D,
    ParentDepth,
    ParentAnchor,
    ParentLink,
    Transform,
    TransformScale,
    ScaleUnreadable,
    ScaleInvalid,
    ScaleKeys,
    ScaleNonuniform,
    ScaleShear,
    TransformAnchor,
    TransformPosition,
    TransformRotation,
    TransformOpacity,
    TransformSamples,
    TransformChannels,
    Animation,
    Expression,
    ParentExpression,
    ParentExpressionFlags,
    ParentExpressionSource,
    ParentExpressionSyntax,
    ParentExpressionLimit,
    ParentExpressionRecord,
    SourceTextExpression,
    PositionExpression,
    Shape,
    Text,
    Effect,
    Source,
    NestedTransform,
    Empty,
}

impl Reason {
    /// Stable, source-independent diagnostic identifier.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Author => "author",
            Self::Diagnostics => "diagnostics",
            Self::Version => "version",
            Self::Control => "control",
            Self::Metadata => "metadata",
            Self::MissingProject => "missing_project",
            Self::AmbiguousProject => "ambiguous_project",
            Self::Payload => "payload",
            Self::Font => "font",
            Self::ProjectBytes => "project_bytes",
            Self::ProjectLimit => "project_limit",
            Self::Root => "root",
            Self::Geometry => "geometry",
            Self::Duration => "duration",
            Self::DurationWorkArea => "duration_work_area",
            Self::DurationClock => "duration_clock",
            Self::DurationFrames => "duration_frames",
            Self::Panel => "panel",
            Self::PanelMissing => "panel_missing",
            Self::PanelId => "panel_id",
            Self::PanelConflict => "panel_conflict",
            Self::PanelPath => "panel_path",
            Self::PanelTarget => "panel_target",
            Self::PanelType => "panel_type",
            Self::Target => "target",
            Self::Channel => "channel",
            Self::Graph => "graph",
            Self::LayerHeader => "layer_header",
            Self::LayerLimit => "layer_limit",
            Self::LayerType => "layer_type",
            Self::Mask => "mask",
            Self::ContourTopology => "contour_topology",
            Self::ContourExtent => "contour_extent",
            Self::ContourOpenStroke => "contour_open_stroke",
            Self::ContourStrokeLine => "contour_stroke_line",
            Self::ContourVertices => "contour_vertices",
            Self::ContourTransform => "contour_transform",
            Self::ContourKeyBudget => "contour_key_budget",

            Self::Matte => "matte",
            Self::Timing => "timing",
            Self::TimingClock => "timing_clock",
            Self::TimingStretch => "timing_stretch",
            Self::TimingWindow => "timing_window",
            Self::TimingRemap => "timing_remap",
            Self::TimingSource => "timing_source",
            Self::Composite => "composite",
            Self::Layer3D => "layer_3d",
            Self::LayerBlend => "layer_blend",
            Self::Adjustment => "adjustment",
            Self::NullLayer => "null_layer",
            Self::ParentMissing => "parent_missing",
            Self::ParentCycle => "parent_cycle",
            Self::ParentTransform => "parent_transform",
            Self::ParentTranslation => "parent_translation",
            Self::ParentRotation => "parent_rotation",
            Self::ParentProjection => "parent_projection",
            Self::ParentChannels => "parent_channels",
            Self::Parent3D => "parent_3d",
            Self::ParentDepth => "parent_depth",
            Self::ParentAnchor => "parent_anchor",
            Self::ParentLink => "parent_link",
            Self::Transform => "transform",
            Self::ScaleUnreadable => "scale_unreadable",
            Self::ScaleInvalid => "scale_invalid",
            Self::ScaleKeys => "scale_keys",
            Self::ScaleNonuniform => "scale_nonuniform",
            Self::ScaleShear => "scale_shear",
            Self::TransformScale => "transform_scale",
            Self::TransformAnchor => "transform_anchor",
            Self::TransformPosition => "transform_position",
            Self::TransformRotation => "transform_rotation",
            Self::TransformOpacity => "transform_opacity",
            Self::TransformSamples => "transform_samples",
            Self::TransformChannels => "transform_channels",
            Self::Animation => "animation",
            Self::Expression => "expression",
            Self::ParentExpression => "parent_expression",
            Self::ParentExpressionFlags => "parent_expression_flags",
            Self::ParentExpressionSource => "parent_expression_source",
            Self::ParentExpressionSyntax => "parent_expression_syntax",
            Self::ParentExpressionLimit => "parent_expression_limit",
            Self::ParentExpressionRecord => "parent_expression_record",
            Self::SourceTextExpression => "source_text_expression",
            Self::PositionExpression => "position_expression",
            Self::Shape => "shape",
            Self::Text => "text",
            Self::Effect => "effect",
            Self::Source => "source",
            Self::NestedTransform => "nested_transform",
            Self::Empty => "empty",
        }
    }
}

impl From<Reason> for DecodeError {
    fn from(reason: Reason) -> Self {
        use Reason::*;
        let stage = match reason {
            Author | Diagnostics | Version | Control | Metadata | MissingProject | AmbiguousProject | Payload | Font => Unsupported::Metadata,
            ProjectBytes | ProjectLimit => Unsupported::Project,
            Root | Geometry | Duration | DurationWorkArea | DurationClock | DurationFrames => Unsupported::Composition,
            Panel | PanelMissing | PanelId | PanelConflict | PanelPath | PanelTarget | PanelType | Target | Channel => Unsupported::Binding,
            Graph
            | LayerHeader
            | LayerLimit
            | LayerType
            | Mask
            | ContourTopology
            | ContourExtent
            | ContourOpenStroke
            | ContourStrokeLine
            | ContourVertices
            | ContourTransform
            | ContourKeyBudget
            | Matte
            | Timing
            | TimingClock
            | TimingStretch
            | TimingWindow
            | TimingRemap
            | TimingSource
            | Composite
            | Layer3D
            | LayerBlend
            | Adjustment
            | NullLayer
            | ParentMissing
            | ParentCycle
            | ParentTransform
            | ParentTranslation
            | ParentRotation
            | ParentProjection
            | ParentChannels
            | Parent3D
            | ParentDepth
            | ParentAnchor
            | ParentLink
            | Transform
            | ScaleUnreadable
            | ScaleInvalid
            | ScaleKeys
            | ScaleNonuniform
            | ScaleShear
            | TransformScale
            | TransformAnchor
            | TransformPosition
            | TransformRotation
            | TransformOpacity
            | TransformSamples
            | TransformChannels
            | Animation
            | Expression
            | ParentExpression
            | ParentExpressionFlags
            | ParentExpressionSource
            | ParentExpressionSyntax
            | ParentExpressionLimit
            | ParentExpressionRecord
            | SourceTextExpression
            | PositionExpression
            | Shape
            | Text
            | Effect
            | Source
            | NestedTransform
            | Empty => Unsupported::Layer,
        };
        Self { stage, reason }
    }
}
