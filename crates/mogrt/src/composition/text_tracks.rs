//! Partial import from the same text documents as T1/T3. Only a unique,
//! nonempty published default can identify an otherwise unbound title.
//! Never promote a child transform to root coordinates.
use super::{Channel, Composition, Content, Target, graph, layers};
use crate::{Kind, Project, ReadReport, Role, Value};
use craft_aep::LayerType;
use std::collections::{HashMap, HashSet};

fn inputs(report: &ReadReport) -> Option<(&[u8], HashMap<&str, &str>)> {
    let t = &report.template;
    let Project::Aep { bytes, .. } = t.project.as_ref()? else { return None };
    if t.kind != Kind::AfterEffects || bytes.len() > 16 << 20 || t.items.len() > 512 {
        return None;
    }
    let mut fields = HashMap::new();
    let mut seen = HashSet::new();
    for item in &t.items {
        if !seen.insert(item.id.as_str()) {
            return None;
        }
        if let Role::Editable { default: Value::Text(value), .. } = &item.role
            && !item.hidden
            && value.len() <= 4096
            && !value.trim().is_empty()
        {
            fields.entry(value.as_str()).and_modify(|id| *id = None).or_insert(Some(item.id.as_str()));
        }
    }
    fields.retain(|_, id| id.is_some());
    if fields.is_empty() || fields.len() > 24 {
        return None;
    }
    Some((bytes, fields.into_iter().filter_map(|(k, id)| Some((k, id?))).collect()))
}

// Resolve only the published text channels, independent of other effects.
// T1 supplies both text and unrelated effect controls. Native27 supplies a
// text binding across a composition boundary.
fn linked(project: &craft_aep::Project<'_, '_>, source: &crate::Template) -> Option<HashMap<String, Target>> {
    let (root, _) = graph::index(project, source)?;
    let item = project.all_items().into_iter().find(|i| i.id() == Some(root) && i.comp().is_some())?;
    super::bindings::text(item.chunk(), source)
}

fn matching<'a>(links: Option<&'a HashMap<String, Target>>, fields: &HashMap<&str, &'a str>, comp: u32, layer: u32, text: &str) -> Option<&'a str> {
    if let Some(bindings) = links {
        let (id, _) = bindings.iter().find(|(_, t)| t.composition == comp && t.layer == layer)?;
        return fields.values().any(|v| *v == id).then_some(id.as_str());
    }
    fields.get(text).copied()
}

const LIMITS: craft_aep::Limits = craft_aep::Limits { max_depth: 48, max_chunks: 100_000 };

/// Recover root text and fully projected children with supported transforms.
/// The resulting subset is never an assertion of full visual compatibility.
pub fn text_tracks(report: &ReadReport) -> Option<Composition> {
    let (bytes, fields) = inputs(report)?;
    let file = craft_aep::parse_with_limits(bytes, LIMITS).ok()?;
    let project = craft_aep::Project::new(&file)?;
    let source = &report.template;
    let (root, comps) = graph::index(&project, source)?;
    let comp = comps.get(&root)?;
    let h = comp.header()?;
    let frame = source.frame.as_ref()?;
    let len = source.duration.as_ref()?;
    let duration = comp.duration_ratio()?;
    if h.time_base.timescale == 0
        || u32::from(h.width) != frame.width
        || u32::from(h.height) != frame.height
        || h.pixel_aspect.num != h.pixel_aspect.den
        || duration.den <= 0
        || i128::from(duration.num) * i128::from(len.denominator) != i128::from(duration.den) * i128::from(len.numerator)
    {
        return None;
    }
    let links = linked(&project, source);
    if let Some(bindings) = &links
        && let Ok(all) = graph::flatten(&project, &comps, root)
    {
        let mut projected = Vec::new();
        let mut controls = HashMap::new();
        for l in all {
            let Content::Text { value, .. } = &l.content else { continue };
            let Some(id) = matching(Some(bindings), &fields, l.composition, l.id, value) else { continue };
            controls.insert(id.to_owned(), *bindings.get(id)?);
            projected.push(l);
        }
        if !projected.is_empty() {
            return Some(Composition { layers: projected, controls, timescale: h.time_base.timescale });
        }
    }
    let mut ids = HashSet::new();
    let mut seen = HashSet::new();
    let mut tracks = vec![];
    let mut controls = HashMap::new();
    for l in comp.layers() {
        let info = l.header()?;
        if !ids.insert(info.id) || ids.len() > 128 {
            return None;
        }
        if info.layer_type != LayerType::Text || !info.is_enabled() || info.is_guide() {
            continue;
        }
        let Some(d) = l.text_document() else { continue };
        let Some(id) = matching(links.as_ref(), &fields, root, info.id, &d.text) else { continue };
        if !seen.insert(id) {
            return None;
        }
        let Ok(mut layer) = layers::convert(&project, l, &h, duration) else { continue };
        layer.composition = root;
        controls.insert(id.to_owned(), Target { composition: root, layer: info.id, channel: Channel::Text });
        tracks.push(layer);
    }
    (!tracks.is_empty()).then_some(Composition { layers: tracks, controls, timescale: h.time_base.timescale })
}

/// A nested title may retain its face and fill even if its transform cannot
/// be projected. Do not copy positions, expressions, effects or timing.
pub fn text_styles(report: &ReadReport) -> HashMap<String, Content> {
    styles(report).unwrap_or_default()
}
fn styles(report: &ReadReport) -> Option<HashMap<String, Content>> {
    let (bytes, fields) = inputs(report)?;
    let file = craft_aep::parse_with_limits(bytes, LIMITS).ok()?;
    let project = craft_aep::Project::new(&file)?;
    let mut result = HashMap::new();
    let mut seen = HashSet::new();
    let mut count = 0;
    let links = linked(&project, &report.template);
    let mut comps = HashSet::new();
    for item in project.all_items() {
        let Some(c) = item.comp() else { continue };
        let cid = item.id()?;
        if !comps.insert(cid) || comps.len() > 128 {
            return None;
        }
        for l in c.layers() {
            count += 1;
            if count > 1024 {
                return None;
            }
            let Some(h) = l.header() else { continue };
            if h.layer_type != LayerType::Text || h.is_guide() || !h.is_enabled() {
                continue;
            }
            let Some(d) = l.text_document() else { continue };
            let Some(id) = matching(links.as_ref(), &fields, cid, h.id, &d.text) else { continue };
            if !seen.insert(id) {
                result.remove(id);
                continue;
            }
            let [a, r, g, b] = d.fill_argb;
            let Some(face) = d.font else { continue };
            if face.is_empty()
                || face.len() > 512
                || d.style_runs.len() != 1
                || !(1.0..=2048.).contains(&d.font_size)
                || ![a, r, g, b].iter().all(|x| (0.0..=1.).contains(x))
            {
                continue;
            }
            result
                .insert(id.to_owned(), Content::Text { value: d.text, face, size: d.font_size, fill: [r, g, b, a].map(|x| x as f32), shadow: None });
        }
    }
    Some(result)
}
