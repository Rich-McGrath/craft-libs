# craft-mogrt

Read a motion graphics template from an owned byte buffer. Start with
`craft_mogrt::read(bytes, &Options::default())`. Store the original package
alongside any imported representation. Treat its identifiers as opaque,
scoped to that revision. Paths in metadata are never resolved.

A fatal error returns no template. A report with `partial` set includes
uncertainty or losses, even when the caller capped diagnostics at zero.
`ExternalFont` and `EffectDependency` are informational. Report consumers
must separately determine render and editing support. Never render a preview
as a substitute for the project. Never log packages, raw labels or values.

## Scope and evidence

The private corpus in `tests/it/local.tsv` maps each observation to an
original export made in a separate, non-coding UI observer session. Source
observations are in its accompanying PROVENANCE.md and matching expected
TOMLs. Additional private tests in `tests/it/native.tsv` use original
artwork created separately in After Effects. Native27 publishes child text
from a precomposition with a fill-only rectangle and linear parent scale.
Expression28 sets a literal opacity and leaves a rotation expression disabled.

- All four definition.json records use API 2.3 and en_US. Duration is in
  seconds. The frame data, preview lengths and T2 project end tick agree
  with 254,016,000,000 ticks per second. Other rates remain unverified.
- T1, T3 and T4 wrap one AEP in project.aegraphic. Use its declared source
  name as a hint only. The client animation flag conflicts with the linked
  parameter flag. The reader reports this without inferring keyframe support.
- T1 establishes group, text, slider, color and checkbox values. The
  display sequence follows the flat control list. A reversed member list is
  retained. Nested groups have no evidence and stay unassigned.
- T2 wraps a gzip project in project.prgraphic. A hidden native layer name
  and an editable text string are the only panel entries. Consumers need
  the project reader for the actual shape and text geometry.
- T3 establishes a font reference. It contains no embedded font binary.
- T4 contains a comment with the same client type as T2's hidden label.
  Its panel has no editable values. The animation is in the project.

## Plain font resources

The generic ZIP reader also recognizes standalone TTF and OTF resources
inside the package or its existing project wrapper. The precise packaging of
embedded fonts in actual Adobe exports remains unverified. The tests construct
their own ZIPs in memory with the existing
Inter Regular OFL-1.1 fixture from crates/ui-contract/fonts/inter. Its source
and subsetting history are in the repository's ATTRIBUTION.md. No additional
font file, proprietary export or third-party template is distributed.

Template.fonts retains every declared name. Template.embedded_fonts exposes
the bytes and internal names of checked, single-face candidates separately.
Only exact PostScript name matches satisfy a declaration. Do not use a file
name as a font identity. Keep matches scoped to the referring project. Treat
the bytes as untrusted inputs to any subsequent renderer. Embedding flags
alone cannot establish redistribution rights.

Both ZIP layers share the default limits of eight candidate files and 16 MiB
of expanded font payloads, with at most 8 MiB each. Structural checks use
craft-font-store. The OpenType OS/2 fsType policy accepts only 0 and 8 for
editable documents. Missing flags, unsupported formats, wrapped or damaged
data produce UnsupportedFont. Repeated internal PostScript names invalidate
all candidates for that name and produce AmbiguousFont. No font is registered,
decrypted, deobfuscated, rewritten or looked up on the local system.

## Limits and tests

Options can tighten the default input, expanded-byte, entry, item and
diagnostic limits. Central directories are limited to 4 MiB, names and
control IDs to 1024 bytes, JSON to 64 levels and 131072 nodes. Both ZIP
layers share one expansion and entry budget. Checks cover ZIP structure
and payload signatures. Downstream media and project decoders still need
independent validation. Ancillary fields remain opaque in the original
bytes. This crate does not install fonts or open any paths.

Set `CRAFT_MOGRT` to the private corpus directory and `CRAFT_MOGRT_REQUIRED=1`
when running `cargo test -p craft-mogrt` to require all four SHA-256 checks.
For the separate originals, set `CRAFT_MOGRT_NATIVE` to their common
directory and `CRAFT_MOGRT_NATIVE_REQUIRED=1` to require their checks.
No packages are committed or downloaded. Tests without these private inputs
report a missing corpus through craft-testkit. Mutations use those same
exports. The contributing observer reported no redistribution licence.

## Embedded composition subset

Call `composition::decode(&report)` separately for supported After Effects
templates. Use `composition::decode_detailed(&report)` for the first
blocking condition. Its error preserves the same `stage` and provides
`reason.code()`, a stable identifier without any source data. For example,
`mask`, `shape`, `expression` and `nested_transform` distinguish placement
limitations from `version`, `panel` and `target` failures.

T1 and T3 match the control ID in CIF3/CCtl to a single CPrp
record. CCId and CLId identify the composition and layer. The UTF-8 JSON
path supplies match names and indices. T1 establishes the Drop Shadow
colour, opacity and shadow-only paths. The effect stores half opacity as
127.5 while the template slider uses 50 percent. T3 confirms the text path
without an effect. T4 and the T1 groups have no property target. T4's
rectangle omits the default red fill and white two-pixel stroke in the AEP.
Its scale keys use source units and fractional scale. Source notes and
the separate import survey confirm these defaults and timing.

The conversion is opt-in and bounded to 16 MiB of project input, 100000
chunks, depth 48, 512 controls, 128 compositions, eight nested levels
and 64 visible layers. Each supported transform accepts up to 512 linear keys.
Same-clock precompositions covering the playback interval support static translation and uniform
scale. A linear scale curve on a precomposition also moves each child about
the parent's anchor. The reader emits position and scale keys at the parent
key times. A varying parent scale combined with varying child position or
scale falls outside this subset because their products need not be linear.
Identical values throughout a linear key sequence count as a constant.

When the declared duration is shorter than the project, require matching
frame rates and a zero-origin work area. Accept a frame-aligned work area
ending exactly at the declared duration. For a full work area, also accept
subframe rounding that preserves the exact count of visible frames.
Compare rational values without rounding. Each contributing layer and nested
composition must cover the whole interval. Keep subsequent source keys so
interpolation before the cut stays intact. Root timing failures distinguish
`duration_clock`, `duration_work_area`, `duration_frames` and invalid or
extended `duration`. In-memory variations of Native27 exercise the work area
and rejection paths. No independently authored trimmed export has been verified.

Use `Composition::key_time_ratio()` for exact seconds per source key unit.
By default this is one over the current timescale. A full, unshifted
composition may use a decimal or nominal clock for an NTSC package rate.
When the durations differ, accept this correspondence only for the rates in
`craft_aep::TimeBase::NTSC` with equal integral frame counts on both clocks.
This case is covered by synthetic timing variations of the original export.

Reject repeated references, cycles and ambiguous roots. Scope the panel to the
root item and prefer CIF3, then CIF2, then CIFO, with no retry after a malformed
panel. T1's CIF2 and CIFO contain all four editable IDs without the two
group rows. These generations may omit groups. A legacy version flag allows compatible 1.x and 2.0–2.2 layouts through
the structural checks. Older versions are exercised using variations on the
approved corpus. Native27 covers two layers in the child composition.
Reject ambiguous or missing
targets and unsupported layers. Do not evaluate expressions, invoke effects
externally, open linked files or register fonts. Unknown styling and layout
can still differ. A successful decode does not imply exact visual parity.

For a leaf layer's unkeyed Opacity or Z Rotation, the reader can parse one
decimal literal of at most 32 bytes as a constant. Disabled literals retain
the stored transform. A panel binding to a channel overridden by an enabled
literal makes the placement unsupported. Reject formulas, identifiers, code,
nondecimal notation, expressions on other properties and mattes in strict
placement. Supported leaf masks are decoded separately. Precomposition
masks still prevent projection.

## Partial text recovery

T1 and Expression28 establish editable root text, including shadow and literal
opacity. Native27 demonstrates child text whose local position cannot be used
as a root position. When strict conversion fails, callers can request text
tracks or typography alone. A valid text binding takes precedence over matching layer text.
Native27 also checks projection of the nested text track through its parent
scale. A variation with an unsupported sibling rectangle retains that bound
text track while strict placement still reports `shape`. These are partial
results. Only unique nonempty
published defaults match, with no layer-name guesses or script execution.
The reader preserves the strict failure stage and reports the first specific
reason through `decode_detailed`. A successful partial match does not establish
the presence of a valid binding for another control.

`composition::panel_summary` counts unique typed text and other paths before
projection. It makes no claim about destination visibility or render support.
Partial recovery discards conflicting IDs and targets and can keep unrelated
controls. For projected text, only validated shadow controls and unanimated,
unoverridden rotation and layer opacity are included alongside text.
If a legacy panel omits all text entries without conflicting records, unique
defaults may still recover typography alone. Unknown properties never
acquire a target by their display name or the shape of their default value.

`composition::verified_text_targets` checks panel text paths against unique
composition and text-layer IDs. It returns IDs and channels only. The source
layer may be hidden or unsupported for rendering. Hidden layers can provide
typography through those explicit targets only, with the source string omitted.

`composition::text_projection_summary` maps verified IDs to stable status
codes such as `hidden_without_link`, `unreachable_source`, `repeated_source`,
`unmatched_default`, `nested_transform` or `projected`. Partial projection
follows up to 16 visible instances in layer order. Each shares the source
ID and all routes for that ID must succeed. Unrelated
branches and unsupported effects can be omitted in this partial mode.
Omitted effects do not expose shadow controls. A projected track alone
cannot certify the complete scene.

Partial placement also recognizes up to eight signed arithmetic terms in
128 bytes on unkeyed opacity or Z rotation. Each term permits one product
or quotient with a constant divisor. A single `time` term can yield linear
keys at the endpoints of a zero-origin interval. No calls, arbitrary names,
code execution, clipping or sampling of nonlinear functions are involved.
In-memory Expression28 variations test these paths.

For a hidden, static controller in a reachable composition, a single visible
dependent may supply geometry when its enabled Source Text expression is
exactly a direct `thisComp.layer(...).text.sourceText` or
`comp("name").layer(...).text.sourceText` reference. Only unambiguous
explicit names and positive one-based layer indices qualify. Multiple
dependents, conflicting panel targets, dynamic selectors and extra statements
are rejected. The projected control keeps its published ID and points at
the visible layer. `verified_text_targets` retains the hidden source ID.
These paths have been tested on in-memory variations of Native27.
