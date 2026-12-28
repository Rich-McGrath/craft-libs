//! Partial import from the same text documents as T1/T3. Only a unique,
//! nonempty published default can identify an otherwise unbound title.
//! Never promote a child transform to root coordinates.
use super::{Channel, Composition, Content, Target, graph, layers};
use crate::{Kind, Project, ReadReport, Role, Value};
use craft_aep::LayerType;
#[path = "support.rs"]
mod support;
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

/// Count unambiguous panel paths (text, other), before scene projection.
/// This does not establish support for a destination's effects or geometry.
pub fn panel_summary(report: &ReadReport) -> Option<(usize, usize)> {
    let t = &report.template;
    let Project::Aep { bytes, .. } = t.project.as_ref()? else { return None };
    if t.kind != Kind::AfterEffects || bytes.len() > 16 << 20 {
        return None;
    }
    let file = craft_aep::parse_with_limits(bytes, LIMITS).ok()?;
    let project = craft_aep::Project::new(&file)?;
    let links = linked(&project, t, false)?;
    let text = links.values().filter(|t| t.channel == Channel::Text).count();
    Some((text, links.len() - text))
}

fn add_controls(result: &mut HashMap<String, Target>, links: &HashMap<String, Target>, l: &super::Layer) {
    for (id, t) in links {
        if (t.composition, t.layer) != (l.composition, l.id) {
            continue;
        }
        let valid = match t.channel {
            Channel::Text => true,
            Channel::FillSource { .. } | Channel::CheckboxSource { .. } => false,
            Channel::Rotation => l.rotations.is_empty() && l.literal.rotation.is_none(),
            Channel::LayerOpacity => l.opacities.is_empty() && l.literal.opacity.is_none(),
            Channel::Color | Channel::Only | Channel::Opacity | Channel::ShadowDistance | Channel::ShadowSoftness => {
                matches!(&l.content, Content::Text { shadow: Some(s), .. } if match t.channel{
                    Channel::Opacity=>s.motion[0].is_empty(),Channel::ShadowDistance=>s.motion[2].is_empty(),Channel::ShadowSoftness=>s.motion[3].is_empty(),_=>true
                })
            }
        };
        if valid {
            result.insert(id.clone(), *t);
        }
    }
}

// Resolve published channels independently of unrelated effects.
// T1 supplies both text and unrelated effect controls. Native27 supplies a
// text binding across a composition boundary.
pub(super) fn linked(project: &craft_aep::Project<'_, '_>, source: &crate::Template, style_only: bool) -> Option<HashMap<String, Target>> {
    let (root, _) = graph::index(project, source)?;
    let item = project.all_items().into_iter().find(|i| i.id() == Some(root) && i.comp().is_some())?;
    match super::bindings::read(item.chunk(), source, true) {
        Ok(panel) if style_only && panel.allow_style_match => None,
        Ok(panel) => Some(panel.links),
        Err(super::Reason::PanelMissing) => None,
        // A conflicting panel cannot authorize a match by string.
        Err(_) => Some(HashMap::new()),
    }
}

fn matching<'a>(links: Option<&'a HashMap<String, Target>>, fields: &HashMap<&str, &'a str>, comp: u32, layer: u32, text: &str) -> Option<&'a str> {
    if let Some(bindings) = links {
        let (id, _) = bindings.iter().find(|(_, t)| t.channel == Channel::Text && t.composition == comp && t.layer == layer)?;
        return fields.values().any(|v| *v == id).then_some(id.as_str());
    }
    fields.get(text).copied()
}

pub(super) const LIMITS: craft_aep::Limits = craft_aep::Limits { max_depth: 48, max_chunks: 100_000 };

/// Published source-text paths with a unique text-layer destination. The
/// layer can be a hidden controller. No source values or render guarantee.
pub fn verified_text_targets(report: &ReadReport) -> HashMap<String, Target> {
    let source = &report.template;
    let Some(Project::Aep { bytes, .. }) = &source.project else { return HashMap::new() };
    if source.kind != Kind::AfterEffects || bytes.len() > 16 << 20 {
        return HashMap::new();
    }
    let Ok(file) = craft_aep::parse_with_limits(bytes, LIMITS) else { return HashMap::new() };
    let Some(project) = craft_aep::Project::new(&file) else { return HashMap::new() };
    linked(&project, source, false).and_then(|links| verified(&project, links)).unwrap_or_default()
}

fn verified(project: &craft_aep::Project<'_, '_>, mut links: HashMap<String, Target>) -> Option<HashMap<String, Target>> {
    // linked() already requires an unambiguous root and unique composition
    // IDs. Account for non-text layers too when checking duplicate layer IDs.
    let mut destinations = HashMap::new();
    let mut count = 0;
    for item in project.all_items() {
        let Some(c) = item.comp() else { continue };
        let cid = item.id()?;
        for l in c.layers() {
            count += 1;
            if count > 1024 {
                return None;
            }
            let h = l.header()?;
            destinations.entry((cid, h.id)).and_modify(|valid| *valid = false).or_insert(h.layer_type == LayerType::Text);
        }
    }
    links.retain(|_, t| t.channel == Channel::Text && destinations.get(&(t.composition, t.layer)) == Some(&true));
    Some(links)
}

/// Recover root text and fully projected children with supported transforms.
/// The resulting subset is never an assertion of full visual compatibility.
pub fn text_tracks(report: &ReadReport) -> Option<Composition> {
    recover(report, &mut HashMap::new(), &mut HashMap::new(), false)
}

/// Partial text recovery plus independently verified shape siblings.
/// The text-only API deliberately keeps its original contract.
pub fn graphic_tracks(report: &ReadReport) -> Option<Composition> {
    recover(report, &mut HashMap::new(), &mut HashMap::new(), true)
}

/// Per published, verified text target, report projection or its first blocker.
/// Values are stable codes with no source values or expression strings.
pub fn text_projection_summary(report: &ReadReport) -> HashMap<String, &'static str> {
    text_projection_details(report).0
}

/// Return projection and capitalization separately. A controller can drive
/// several visible layers even when its original case switch is unresolved.
pub fn text_projection_details(report: &ReadReport) -> (HashMap<String, &'static str>, HashMap<String, &'static str>) {
    let mut reasons = verified_text_targets(report).into_keys().map(|id| (id, "unmatched_default")).collect();
    let mut cases = HashMap::new();
    recover(report, &mut reasons, &mut cases, false);
    (reasons, cases)
}

fn recover(
    report: &ReadReport,
    reasons: &mut HashMap<String, &'static str>,
    cases: &mut HashMap<String, &'static str>,
    shapes: bool,
) -> Option<Composition> {
    let (bytes, fields) = inputs(report)?;
    let file = craft_aep::parse_with_limits(bytes, LIMITS).ok()?;
    let project = craft_aep::Project::new(&file)?;
    let source = &report.template;
    let (root, comps) = graph::index(&project, source)?;
    let comp = comps.get(&root)?;
    let h = comp.header()?;
    let frame = source.frame.as_ref()?;
    let len = source.duration.as_ref()?;
    let (duration, key_time) =
        graph::playback(&h, comp.duration_ratio()?, len, frame.fps.as_ref()).map_err(|e| reasons.values_mut().for_each(|r| *r = e.code())).ok()?;
    if h.time_base.timescale == 0
        || u32::from(h.width) != frame.width
        || u32::from(h.height) != frame.height
        || h.pixel_aspect.num != h.pixel_aspect.den
    {
        reasons.values_mut().for_each(|r| *r = "geometry");
        return None;
    }
    let links = linked(&project, source, false);
    if let Some(bindings) = &links {
        let mut projected = Vec::new();
        let mut controls = HashMap::new();
        for (id, target) in bindings {
            if target.channel != Channel::Text || !fields.values().any(|v| *v == id) {
                continue;
            }
            let mut case = None;
            let mut one = || {
                let destinations = match graph::routes(&comps, root, target) {
                    Ok(paths) => vec![(*target, paths)],
                    Err("hidden_source") => {
                        let mut all = Vec::new();
                        for dest in super::dependent::resolve(&comps, root, *target, &mut case)? {
                            if bindings.values().any(|v| *v == dest) {
                                return Err("dependent_conflict");
                            }
                            all.push((dest, graph::routes(&comps, root, &dest)?));
                        }
                        all
                    }
                    Err(reason) => return Err(reason),
                };
                let shared = destinations.len() > 1;
                let identity = if shared { *target } else { destinations.first().ok_or("unreachable_source")?.0 };
                let mut instances = Vec::new();
                let mut failure = None;
                for (dest, paths) in destinations {
                    if instances.len() + paths.len() > 16 {
                        return Err("dependent_limit");
                    }
                    let dependent = dest != *target;
                    for (path, order) in paths {
                        let mut selected = match graph::flatten(
                            &project,
                            &comps,
                            root,
                            graph::Scope { duration, path: Some(&path), dependent, shape_group: None },
                        ) {
                            Ok(layers) => layers,
                            Err(e) => {
                                failure.get_or_insert(e.code());
                                continue;
                            }
                        };
                        let mut l = selected.pop().ok_or("unreachable_source")?;
                        let Content::Text { value, .. } = &mut l.content else { return Err("target") };
                        if !selected.is_empty() || (l.composition, l.id) != (dest.composition, dest.layer) {
                            return Err("target");
                        }
                        if dependent {
                            *value = fields.iter().find(|(_, v)| **v == id).map(|(s, _)| s.to_string()).ok_or("unmatched_default")?;
                        }
                        // Multiple dependents share a published identity. Preserve
                        // every path's independently sampled transform and style.
                        if shared {
                            l.composition = identity.composition;
                            l.id = identity.layer;
                        }
                        instances.push((order, l));
                    }
                }
                if instances.is_empty() {
                    return Err(failure.unwrap_or("unreachable_source"));
                }
                Ok((identity, instances, shared, failure.is_some()))
            };
            let reason = match one() {
                Ok((_, instances, _, _)) if projected.len() + instances.len() > 64 => return None,
                Ok((dest, instances, shared, incomplete)) => {
                    let omitted = instances.iter().any(|(_, l)| l.omitted_parent_expression());
                    let multiple = instances.len() > 1;
                    for (_, l) in &instances {
                        if !shared {
                            add_controls(&mut controls, bindings, l);
                        }
                    }
                    controls.insert(id.clone(), dest);
                    projected.extend(instances);
                    if incomplete && omitted {
                        "partial_instances_without_parent_expression"
                    } else if incomplete {
                        "partial_instances"
                    } else if omitted {
                        "projected_without_parent_expression"
                    } else if shared {
                        "projected_dependents"
                    } else if dest != *target {
                        "projected_dependent"
                    } else if multiple {
                        "projected_instances"
                    } else {
                        "projected"
                    }
                }
                Err(code) => code,
            };
            if let Some(code) = case {
                cases.insert(id.clone(), code);
            }
            if let Some(slot) = reasons.get_mut(id) {
                *slot = reason;
            }
        }
        if shapes && !projected.is_empty() {
            support::append(&project, &comps, root, duration, &mut projected);
            let settings = craft_aep::ProjectSettings::read(&file);
            if settings.linearize || settings.blend_linear {
                for (_, l) in &mut projected {
                    if l.literal.fx_channels.contains("vector_plate") || l.literal.radial.is_some() || l.literal.ramp.is_some() {
                        l.literal.fx_channels.insert("vector_linear_blend");
                    }
                }
            }
        }
        projected.sort_by(|a, b| a.0.cmp(&b.0));
        let mut layers = projected.into_iter().map(|(_, l)| l).collect::<Vec<_>>();
        graph::reconcile_blur(&mut layers);
        for (id, t) in bindings {
            if let Channel::FillSource { effect, parameter } = t.channel
                && layers.iter().any(|l| {
                    let key = Some((t.composition, t.layer, effect, parameter));
                    l.literal.stroke_source == key
                        || l.literal.fill_source == key
                        || l.literal.shadow_source == key
                        || l.literal.glow_sources.contains(&key)
                        || l.literal.ramp_sources.contains(&key)
                        || l.literal.overlay_source == key
                        || l.literal.midtone.map(|v| v.0) == key
                })
            {
                controls.insert(id.clone(), *t);
            }
        }
        return (!layers.is_empty()).then_some(Composition {
            layers,
            controls,
            timescale: h.time_base.timescale,
            frame_units: h.time_base.frame_duration,
            key_time,
        });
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
        if l.track_matte().is_some() || info.layer_type != LayerType::Text || !info.is_enabled() || info.is_guide() || info.parent_id.is_some() {
            continue;
        }
        let Some(d) = l.text_document() else { continue };
        let Some(id) = matching(links.as_ref(), &fields, root, info.id, &d.text) else { continue };
        if !seen.insert(id) {
            return None;
        }
        let Ok(mut layer) = layers::convert(&project, l, &h, duration, true, false, None) else { continue };
        layer.composition = root;
        controls.insert(id.to_owned(), Target { composition: root, layer: info.id, channel: Channel::Text });
        tracks.push(layer);
    }
    (!tracks.is_empty()).then_some(Composition {
        layers: tracks,
        controls,
        timescale: h.time_base.timescale,
        frame_units: h.time_base.frame_duration,
        key_time,
    })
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
    let links = match linked(&project, &report.template, true) {
        Some(links) => Some(verified(&project, links)?),
        None => None,
    };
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
            let hidden = h.is_guide() || !h.is_enabled();
            if h.layer_type != LayerType::Text || (hidden && links.is_none()) {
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
            let value = if hidden { String::new() } else { d.text };
            result.insert(id.to_owned(), Content::Text { value, face, size: d.font_size, fill: [r, g, b, a].map(|x| x as f32), shadow: None });
        }
    }
    Some(result)
}
