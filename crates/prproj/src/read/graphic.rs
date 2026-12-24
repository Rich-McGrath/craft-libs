//! Static graphic projects. Evidence: T2 (local original user-directed native
//! graphic and its expected TOML), described in docs/prproj-format.md.
//! This entry point handles the inner project only, with tighter limits than
//! a general timeline. Reject ambiguous geometry instead of fabricating layers.
use super::{Objects, Result, Tick, child, child_text, error, frame_rect_size, frame_size, referred, static_parameter_value, ticks, xml};
use base64::Engine as _;
use roxmltree::Node;
use std::{borrow::Cow, collections::BTreeMap, io::Read};

/// One static video graphic in its original frame.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Graphic {
    /// Width and height in pixels.
    pub canvas: [u32; 2],
    /// Length of the single video item.
    pub duration: Tick,
    /// Components in source order, front first.
    pub layers: Vec<GraphicLayer>,
}

impl Graphic {
    /// Bound layer count, dynamic strings and repeated uses together, independently
    /// of the size of a compressed file or a shared XML object.
    pub(super) fn retained_bytes(&self) -> usize {
        self.layers
            .iter()
            .map(|l| {
                let content = match &l.content {
                    GraphicContent::Text { text, face } => text.len() + face.len(),
                    GraphicContent::Rectangle { .. } => 0,
                };
                std::mem::size_of::<GraphicLayer>() + l.label.len() + content
            })
            .sum()
    }
}

/// The transform subset confirmed on static graphic layers.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[non_exhaustive]
pub struct GraphicLayer {
    /// Optional instance label, independent of the actual text.
    pub label: String,
    /// Layer position in source canvas pixels.
    pub position: [f64; 2],
    /// Uniform scale in percent.
    pub scale: f64,
    /// Single-run typography when confirmed by the style fixtures.
    pub text_style: Option<TextAppearance>,
    /// One editable layer.
    pub content: GraphicContent,
}

/// Single-run text appearance from controlled Premiere exports.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TextAppearance {
    /// Font size in source pixels.
    pub size: f32,
    /// Paragraph alignment (left, center, right).
    pub alignment: u32,
    /// Solid RGB text fill.
    pub fill: [u8; 3],
}

/// Static values verified in a native graphic. Additional styling (including
/// strokes and shadows) is not reconstructed. Consumers
/// should report that limitation, even on a successful read.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[non_exhaustive]
pub enum GraphicContent {
    /// Single text run with its referenced font.
    Text {
        /// Source text, preserving whitespace.
        text: String,
        /// PostScript font name, not an embedded font.
        face: String,
    },
    /// Axis-aligned path with four corners and a centred anchor.
    Rectangle {
        /// Unscaled width and height.
        size: [f32; 2],
        /// RGB fill bytes.
        rgb: [u8; 3],
    },
}

fn unsupported() -> crate::Error {
    error("unsupported or invalid static graphic project")
}

fn only<T>(mut nodes: impl Iterator<Item = T>) -> Option<T> {
    let first = nodes.next()?;
    nodes.next().is_none().then_some(first)
}

fn graphic_bytes(bytes: &[u8]) -> Result<Cow<'_, [u8]>> {
    const LIMIT: usize = 8 * 1024 * 1024;
    if bytes.len() > LIMIT {
        return Err(error("graphic project exceeds 8 MiB input limit"));
    }
    let data = if bytes.starts_with(&[31, 139]) {
        let mut out = Vec::new();
        flate2::read::MultiGzDecoder::new(bytes).take(LIMIT as u64 + 1).read_to_end(&mut out).map_err(|_| error("invalid gzip graphic project"))?;
        if out.len() > LIMIT {
            return Err(error("expanded graphic project exceeds 8 MiB limit"));
        }
        Cow::Owned(out)
    } else {
        Cow::Borrowed(bytes)
    };
    Ok(data)
}

/// Independently read static text placements using T2's named text
/// components. For partial projects only. The caller must match unique
/// published values before using any result. No inference from layer order.
pub fn read_text_placements(bytes: &[u8], canvas: [u32; 2]) -> Result<Vec<GraphicLayer>> {
    frame_size(canvas[0], canvas[1])?;
    let data = graphic_bytes(bytes)?;
    let source = std::str::from_utf8(&data).map_err(|_| unsupported())?;
    let doc = roxmltree::Document::parse_with_options(source, roxmltree::ParsingOptions { nodes_limit: 100_000, ..Default::default() })
        .map_err(|_| unsupported())?;
    let root = doc.root_element();
    if !root.has_tag_name("PremiereData") {
        return Err(unsupported());
    }
    let objects = Objects::index(root, None).map_err(|_| unsupported())?;
    let mut used = std::collections::HashSet::new();
    let mut result = Vec::new();
    for node in root.children().filter(|n| n.has_tag_name("VideoFilterComponent")) {
        if child_text(node, "MatchName").as_deref() != Some("AE.ADBE Text") {
            continue;
        }
        if result.len() >= 64 {
            return Err(unsupported());
        }
        let component = child(node, "Component").ok_or_else(unsupported)?;
        let mut values = BTreeMap::new();
        for p in child(component, "Params").ok_or_else(unsupported)?.children().filter(Node::is_element) {
            let param = referred(Some(p), &objects.ids, "ObjectRef").filter(|n| used.insert(n.id())).ok_or_else(unsupported)?;
            let Some(key) = child_text(param, "ParameterID").and_then(|s| s.parse::<u8>().ok()) else { continue };
            if key > 9 {
                continue;
            }
            if !matches!(child_text(param, "IsTimeVarying").as_deref(), None | Some("false" | "0"))
                || child(param, "Keyframes").is_some()
                || values.insert(key, param).is_some()
            {
                return Err(unsupported());
            }
        }
        let text = payload(*values.get(&1).ok_or_else(unsupported)?).ok_or_else(unsupported)?;
        let content = Record(&text).text().ok_or_else(unsupported)?;
        let point = |key| -> Option<[f64; 2]> {
            let v = static_parameter_value(*values.get(&key)?)?;
            let (x, y) = v.split_once(':')?;
            Some([x.parse::<f64>().ok()? * f64::from(canvas[0]), y.parse::<f64>().ok()? * f64::from(canvas[1])])
        };
        let scalar = |key| static_parameter_value(*values.get(&key)?).and_then(|s| s.parse::<f64>().ok());
        let mut position = point(3).ok_or_else(unsupported)?;
        let scale = scalar(4).ok_or_else(unsupported)?;
        if !(0.0..=4000.0).contains(&scale) || scalar(7).is_some_and(|v| v != 0.) || scalar(8).is_some_and(|v| v != 100.) {
            return Err(unsupported());
        }
        let anchor = point(9).ok_or_else(unsupported)?;
        for (v, a) in position.iter_mut().zip(anchor) {
            *v -= a * scale / 100.;
            if !v.is_finite() || v.abs() > 1_000_000. {
                return Err(unsupported());
            }
        }
        result.push(GraphicLayer { label: String::new(), content, position, scale, text_style: Record(&text).style() });
    }
    Ok(result)
}

/// Read a single static graphic from a gzip or plain project, without I/O.
/// Requires one video track and clip, with up to 64 text and rectangle layers.
/// Other structures return a parse error. No path from the project is opened.
pub fn read_graphic(bytes: &[u8]) -> Result<Graphic> {
    let data = graphic_bytes(bytes)?;
    let source = std::str::from_utf8(&data).map_err(|_| unsupported())?;
    let doc = roxmltree::Document::parse_with_options(source, roxmltree::ParsingOptions { nodes_limit: 100_000, ..Default::default() })
        .map_err(|_| unsupported())?;
    let root = doc.root_element();
    if !root.has_tag_name("PremiereData") {
        return Err(unsupported());
    }
    let objects = Objects::index(root, None).map_err(|_| unsupported())?;
    let unique = |tag: &str| only(root.children().filter(|n| n.has_tag_name(tag))).ok_or_else(unsupported);
    let seq = unique("Sequence")?;
    let group = unique("VideoTrackGroup")?;
    let track = unique("VideoClipTrack")?;
    let item = unique("VideoClipTrackItem")?;
    let groups = child(seq, "TrackGroups").ok_or_else(unsupported)?;
    let tracks = child(group, "TrackGroup").and_then(|g| child(g, "Tracks")).ok_or_else(unsupported)?;
    let items = child(track, "ClipTrack").and_then(|n| child(n, "ClipItems")).and_then(|n| child(n, "TrackItems")).ok_or_else(unsupported)?;
    if !groups.children().filter(|n| n.has_tag_name("TrackGroup")).any(|n| referred(child(n, "Second"), &objects.ids, "ObjectRef") == Some(group))
        || referred(only(tracks.children().filter(|n| n.has_tag_name("Track"))), &objects.uids, "ObjectURef") != Some(track)
        || referred(only(items.children().filter(|n| n.has_tag_name("TrackItem"))), &objects.ids, "ObjectRef") != Some(item)
    {
        return Err(unsupported());
    }
    let (w, h) = frame_rect_size(&child_text(item, "FrameRect").ok_or_else(unsupported)?)?;
    frame_size(w, h)?;
    if child_text(item, "PixelAspectRatio").as_deref() != Some("1,1") || child_text(group, "FrameRect") != child_text(item, "FrameRect") {
        return Err(unsupported());
    }
    let clip = child(item, "ClipTrackItem").ok_or_else(unsupported)?;
    let timing = child(clip, "TrackItem").ok_or_else(unsupported)?;
    let duration = ticks(child_text(timing, "End").as_deref(), Tick::ZERO).map_err(|_| unsupported())?;
    if duration <= Tick::ZERO || !matches!(child_text(timing, "Start").as_deref(), None | Some("0")) {
        return Err(unsupported());
    }
    let mut budget = usize::MAX;
    layers(clip, &objects, [w, h], duration, &mut budget)
}

// T2's native project uses the same component chain on a timeline video clip.
// Resolve each placement independently. Never treat component IDs as MOGRT control IDs.
pub(super) fn instance<'a, 'i>(item: Node<'a, 'i>, objects: &Objects<'a, 'i>, duration: Tick, work: &mut usize) -> Result<Graphic> {
    if !item.has_tag_name("VideoClipTrackItem") || child_text(item, "PixelAspectRatio").as_deref() != Some("1,1") {
        return Err(unsupported());
    }
    let (w, h) = frame_rect_size(&child_text(item, "FrameRect").ok_or_else(unsupported)?)?;
    frame_size(w, h)?;
    let clip = child(item, "ClipTrackItem").ok_or_else(unsupported)?;
    layers(clip, objects, [w, h], duration, work)
}

fn layers<'a, 'i>(clip: Node<'a, 'i>, objects: &Objects<'a, 'i>, [w, h]: [u32; 2], duration: Tick, work: &mut usize) -> Result<Graphic> {
    let chain = referred(child(clip, "ComponentOwner").and_then(|n| child(n, "Components")), &objects.ids, "ObjectRef")
        .filter(|n| n.has_tag_name("VideoComponentChain"))
        .and_then(|n| child(n, "ComponentChain"))
        .and_then(|n| child(n, "Components"))
        .ok_or_else(unsupported)?;
    super::spend(work, chain)?;
    let mut layers = Vec::new();
    // No object may be revisited: repeated references must not amplify decoded payload sizes.
    let mut used = std::collections::HashSet::new();
    for ptr in chain.children().filter(Node::is_element) {
        if layers.len() >= 64 || !ptr.has_tag_name("Component") || ptr.attribute("Index").and_then(|s| s.parse().ok()) != Some(layers.len()) {
            return Err(unsupported());
        }
        let filter = referred(Some(ptr), &objects.ids, "ObjectRef")
            .filter(|n| n.has_tag_name("VideoFilterComponent") && used.insert(n.id()))
            .ok_or_else(unsupported)?;
        super::spend(work, filter)?;
        let component = child(filter, "Component").ok_or_else(unsupported)?;
        let mut params = BTreeMap::new();
        for p in child(component, "Params").ok_or_else(unsupported)?.children().filter(Node::is_element) {
            let param = referred(Some(p), &objects.ids, "ObjectRef").filter(|n| used.insert(n.id())).ok_or_else(unsupported)?;
            super::spend(work, param)?;
            let id = child_text(param, "ParameterID").and_then(|s| s.parse::<u8>().ok()).ok_or_else(unsupported)?;
            if !p.has_tag_name("Param")
                || !matches!(child_text(param, "IsTimeVarying").as_deref(), None | Some("false" | "0"))
                || child(param, "Keyframes").is_some()
                || params.insert(id, param).is_some()
            {
                return Err(unsupported());
            }
        }
        let label = child_text(component, "InstanceName").unwrap_or_default().into_owned();
        let layer = layer(&params, child_text(filter, "MatchName").as_deref(), [w, h], label).ok_or_else(unsupported)?;
        layers.push(layer);
    }
    if layers.is_empty() {
        return Err(unsupported());
    }
    Ok(Graphic { canvas: [w, h], duration, layers })
}

/// In T2 the final printable string can be a font name. Prefer the text run
/// over the generic caption envelope scan, even when a title has no letters.
pub(super) fn run(bytes: &[u8]) -> Option<String> {
    let record = Record(bytes);
    let first = record.single(record.root()?, 0)?;
    record.string(record.target(record.field(first, 0, 4)?)?)
}

fn payload(n: Node<'_, '_>) -> Option<Vec<u8>> {
    let v = child(n, "StartKeyframeValue")?;
    if v.attribute("Encoding") != Some("base64") || v.range().len() > 1024 * 1024 {
        return None;
    }
    base64::engine::general_purpose::STANDARD.decode(xml::text(v).as_bytes()).ok()
}

fn layer(params: &BTreeMap<u8, Node<'_, '_>>, name: Option<&str>, [w, h]: [u32; 2], label: String) -> Option<GraphicLayer> {
    let mut text_style = None;
    let (id, content) = match name? {
        "AE.ADBE Shape" => {
            let size = rectangle(&payload(*params.get(&1)?)?)?;
            let rgb = Record(&payload(*params.get(&2)?)?).fill(size)?;
            (4u8, GraphicContent::Rectangle { size, rgb })
        }
        "AE.ADBE Text" => {
            let data = payload(*params.get(&1)?)?;
            let r = Record(&data);
            text_style = r.style();
            (3, r.text()?)
        }
        _ => return None,
    };
    let get = |offset: u8| static_parameter_value(*params.get(&(id + offset))?);
    let point = |offset| {
        let raw = get(offset)?;
        let (x, y) = raw.split_once(':')?;
        let p = [x.parse::<f64>().ok()? * f64::from(w), y.parse::<f64>().ok()? * f64::from(h)];
        p.iter().all(|v| v.abs() <= 1_000_000.0).then_some(p)
    };
    let position = point(0)?;
    let scale = get(1)?.parse::<f64>().ok()?;
    let anchor = point(6)?;
    let center = match content {
        GraphicContent::Rectangle { size, .. } => size.map(|x| f64::from(x) * 0.5),
        GraphicContent::Text { .. } => [0.0; 2],
    };
    if !(0.0..=4000.0).contains(&scale)
        || get(3)? != "true"
        || get(4)?.parse::<f64>().ok()? != 0.0
        || get(5)?.parse::<f64>().ok()? != 100.0
        || (anchor[0] - center[0]).abs() > 0.001
        || (anchor[1] - center[1]).abs() > 0.001
    {
        return None;
    }
    Some(GraphicLayer { label, position, scale, content, text_style })
}

// T2 path: closed, four uncurved vertices. Reject any noncoincident handles.
fn rectangle(b: &[u8]) -> Option<[f32; 2]> {
    if b.len() != 121 || b[..8] != [2, 0, 0, 0, 4, 0, 0, 0] || b[120] != 1 {
        return None;
    }
    let mut points = [[0.0; 2]; 4];
    for (v, p) in b[8..120].as_chunks::<28>().0.iter().zip(&mut points) {
        if v[..4] != [0; 4] || v[4..12] != v[12..20] || v[4..12] != v[20..28] {
            return None;
        }
        *p = [f32::from_le_bytes(v[4..8].try_into().ok()?), f32::from_le_bytes(v[8..12].try_into().ok()?)];
    }
    let [w, h] = points[2];
    (w > 0.0 && h > 0.0 && w <= 100_000.0 && h <= 100_000.0 && points == [[0., 0.], [w, 0.], [w, h], [0., h]]).then_some([w, h])
}

// T2 Appearance and Source Text share a length-prefixed record. Follow the
// observed relative offsets, never search the payload for likely colours/text.
struct Record<'a>(&'a [u8]);

impl Record<'_> {
    fn word(&self, i: usize) -> Option<usize> {
        Some(u32::from_le_bytes(self.0.get(i..)?.first_chunk::<4>()?.to_owned()) as usize)
    }
    fn target(&self, i: usize) -> Option<usize> {
        let delta = self.word(i)?;
        let at = i.checked_add(delta)?;
        (delta >= 4 && at < self.0.len()).then_some(at)
    }
    fn field(&self, table: usize, slot: usize, width: usize) -> Option<usize> {
        let distance = i32::from_le_bytes(*self.0.get(table..)?.first_chunk::<4>()?);
        let header = table.checked_add_signed(-(i64::from(distance)) as isize)?;
        if header >= self.0.len() {
            return None;
        }
        let short = |i| Some(usize::from(u16::from_le_bytes(*self.0.get(i..)?.first_chunk::<2>()?)));
        let index = 4 + slot * 2;
        let end = header.checked_add(short(header)?)?;
        if index + 2 > short(header)? || end > self.0.len() || (end > table && header < table.checked_add(short(header + 2)?)?) {
            return None;
        }
        let offset = short(header + index)?;
        if offset < 4 || offset + width > short(header + 2)? || table + short(header + 2)? > self.0.len() {
            return None;
        }
        Some(table + offset)
    }
    fn root(&self) -> Option<usize> {
        if self.word(0)? != self.0.len().checked_sub(12)? || self.word(4)? != 0 || self.word(8)? != 0x11223344 {
            return None;
        }
        self.target(self.field(self.target(12)?, 0, 4)?)
    }
    fn fill(&self, size: [f32; 2]) -> Option<[u8; 3]> {
        let root = self.root()?;
        for (slot, dim) in [(24, size[0]), (25, size[1])] {
            if self.word(self.field(root, slot, 4)?)? != dim.to_bits() as usize {
                return None;
            }
        }
        let color = self.target(self.field(root, 0, 4)?)?;
        let channel = |slot| self.0.get(self.field(color, slot, 1)?).copied();
        Some([channel(0)?, channel(1)?, channel(2)?])
    }
    fn single(&self, node: usize, slot: usize) -> Option<usize> {
        let vector = self.target(self.field(node, slot, 4)?)?;
        if self.word(vector)? != 1 {
            return None;
        }
        self.target(vector + 4)
    }
    fn string(&self, i: usize) -> Option<String> {
        let tail = self.0.get(i + 4..)?;
        let len = self.word(i)?;
        if tail.get(len) != Some(&0) {
            return None;
        }
        Some(std::str::from_utf8(tail.get(..len)?).ok()?.to_owned())
    }
    // Size is absent at T2's default 100 and present as 72 in StyleA.
    // Read only the single run, never a guessed offset in a binary blob.
    fn style(&self) -> Option<TextAppearance> {
        let root = self.root()?;
        let line = self.single(root, 0)?;
        let style = self.target(self.field(line, 1, 4)?)?;
        let size = match self.field(style, 1, 4) {
            Some(at) => f32::from_bits(self.word(at)? as u32),
            None => 100.,
        };
        if !(1.0..=2000.).contains(&size) {
            return None;
        }
        let alignment = match self.field(root, 4, 4).and_then(|p| self.word(p)).unwrap_or(0) {
            0 => 0,
            2 => 1,
            1 => 2,
            _ => return None,
        };
        // StyleB changed only the solid text fill from white to #C04020.
        let fill = if let Some(pointer) = self.field(style, 2, 4) {
            let rgb = self.target(pointer)?;
            let channel = |slot| self.0.get(self.field(rgb, slot, 1)?).copied();
            [channel(0)?, channel(1)?, channel(2)?]
        } else {
            [255; 3]
        };
        Some(TextAppearance { size, alignment, fill })
    }
    fn text(&self) -> Option<GraphicContent> {
        let root = self.root()?;
        let text = run(self.0)?;
        let face = self.string(self.single(root, 1)?)?;
        Some(GraphicContent::Text { text, face })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_testkit::hostile::{HammerConfig, hammer};

    #[test]
    fn private_style_originals() {
        let Some(root) = std::env::var_os("CRAFT_PRPROJ_STYLES") else { return };
        let red = [192, 64, 32];
        for (name, size, alignment, fill) in
            [("StyleA", 72., 1, [255; 3]), ("StyleB", 72., 1, red), ("StyleC", 126., 2, red), ("StyleD", 126., 0, red)]
        {
            let path = std::path::Path::new(&root).join(format!("{name}.prproj"));
            let layers = read_text_placements(&std::fs::read(path).unwrap(), [1920, 1080]).unwrap();
            assert_eq!(layers.len(), 1, "{name}");
            assert_eq!(layers[0].position, [960., 540.]);
            assert_eq!(layers[0].text_style, Some(TextAppearance { size, alignment, fill }), "{name}");
        }
    }

    #[test]
    fn a_curved_segment_cannot_be_flattened_to_its_bounding_box() {
        // Original generated geometry. No source project bytes.
        let mut path = Vec::from([2, 0, 0, 0, 4, 0, 0, 0]);
        for (x, y) in [(0f32, 0f32), (50., 0.), (50., 40.), (0., 40.)] {
            path.extend([0; 4]);
            for _ in 0..3 {
                path.extend(x.to_le_bytes());
                path.extend(y.to_le_bytes());
            }
        }
        path.push(1);
        assert_eq!(rectangle(&path), Some([50., 40.]));
        path[12..16].copy_from_slice(&9f32.to_le_bytes());
        assert_eq!(rectangle(&path), None);
    }

    #[test]
    fn corrupt_relative_offsets_remain_bounded() {
        // Generated tables with a single run and a separate font vector.
        // The strings are deliberately out of the order seen in T2.
        let mut seed = [88u32, 0, 0x11223344, 12, 0x00080006, 4, 8, 12, 0x000c0008, 0x00080004, 8, 8, 12, 1, 20, 1, 28, 0x00080006, 4, 8, 4, 3]
            .map(u32::to_le_bytes)
            .concat();
        seed.extend(b"A B\0");
        seed.extend(3u32.to_le_bytes());
        seed.extend(b"Foo\0");
        assert_eq!(Record(&seed).text(), Some(GraphicContent::Text { text: "A B".into(), face: "Foo".into() }));
        hammer(&HammerConfig::new("graphic records", 1000), &seed, |b| {
            let _ = Record(b).text();
            let _ = Record(b).fill([50., 40.]);
            let _ = rectangle(b);
        });
    }
}
