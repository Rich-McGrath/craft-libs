//! T1 and T3: CIF3 contains CCtl entries with a source identifier and a
//! CPrp target. T4's comment and T1 groups intentionally have no target.
use super::{Channel, Reason as R, Target};
use crate::{Role, Template, Value};
use craft_aep::Node;
use std::collections::HashMap;

pub(super) fn number(c: Node<'_, '_>, id: &[u8; 4]) -> Option<u32> {
    let mut fields = c.children().filter(|v| v.is(id));
    let bytes = fields.next()?.bytes()?;
    if fields.next().is_some() {
        return None;
    }
    Some(u32::from_be_bytes(bytes.try_into().ok()?))
}

fn channel(bytes: &[u8]) -> Option<Channel> {
    if bytes.len() > 4096 {
        return None;
    }
    let json = crate::json::parse(bytes).ok()?;
    let path = json.as_object()?;
    let part = |key: &str| {
        let p = path.get(key)?;
        Some((p.get("matchName")?.as_str()?, p.get("index")?.as_u64()?))
    };
    const GROUP: u64 = u32::MAX as u64;
    match (path.len(), part("0")?, part("1")?) {
        (2, ("ADBE Text Properties", GROUP), ("ADBE Text Document", GROUP)) => Some(Channel::Text),
        (2, ("ADBE Transform Group", GROUP), ("ADBE Opacity", GROUP)) => Some(Channel::LayerOpacity),
        (2, ("ADBE Transform Group", GROUP), ("ADBE Rotate Z", GROUP)) => Some(Channel::Rotation),
        (3, ("ADBE Effect Parade", GROUP), ("ADBE Checkbox Control", slot)) if slot < 128 && part("2")? == ("ADBE Checkbox Control-0001", 1) => {
            Some(Channel::CheckboxSource { effect: slot as usize })
        }
        (3, ("ADBE Effect Parade", GROUP), (name, slot))
            if slot < 128 && matches!(name, "ADBE Color Control" | "ADBE Fill" | "ADBE Tritone" | "ADBE Ramp") =>
        {
            let parameter = match (name, part("2")?) {
                ("ADBE Color Control", ("ADBE Color Control-0001", 1)) => 1,
                ("ADBE Fill", ("ADBE Fill-0002", 2)) => 2,
                ("ADBE Tritone", ("ADBE Tritone-0001", 1)) => 1,
                ("ADBE Tritone", ("ADBE Tritone-0002", 2)) => 2,
                ("ADBE Tritone", ("ADBE Tritone-0003", 3)) => 3,
                ("ADBE Ramp", ("ADBE Ramp-0002", 2)) => 2,
                ("ADBE Ramp", ("ADBE Ramp-0004", 4)) => 4,
                _ => return None,
            };
            Some(Channel::FillSource { effect: slot as usize, parameter })
        }
        (3, ("ADBE Effect Parade", GROUP), ("ADBE Drop Shadow", 0)) => match part("2")? {
            ("ADBE Drop Shadow-0001", 1) => Some(Channel::Color),
            ("ADBE Drop Shadow-0002", 2) => Some(Channel::Opacity),
            ("ADBE Drop Shadow-0004", 4) => Some(Channel::ShadowDistance),
            ("ADBE Drop Shadow-0005", 5) => Some(Channel::ShadowSoftness),
            ("ADBE Drop Shadow-0006", 6) => Some(Channel::Only),
            _ => None,
        },
        _ => None,
    }
}

type Links = HashMap<String, Target>;

fn target(c: Node<'_, '_>) -> Result<Target, R> {
    let mut props = c.children().filter(|x| x.is_list(b"CPrp"));
    let p = props.next().ok_or(R::PanelTarget)?;
    if props.next().is_some() || number(c, b"CprC") != Some(1) {
        return Err(R::PanelTarget);
    }
    let mut paths = p.children().filter(|x| x.is(b"Utf8"));
    let channel = paths.next().and_then(|n| n.bytes()).and_then(channel).ok_or(R::PanelPath)?;
    if paths.next().is_some() {
        return Err(R::PanelPath);
    }
    Ok(Target { composition: number(p, b"CCId").ok_or(R::PanelTarget)?, layer: number(p, b"CLId").ok_or(R::PanelTarget)?, channel })
}

fn compatible(role: &Role, channel: Channel) -> bool {
    let Role::Editable { default, .. } = role else { return false };
    if matches!(channel, Channel::ShadowDistance | Channel::ShadowSoftness) {
        return matches!(default, Value::Slider{value,min:Some(min),max:Some(max)} if *min>=0. && min<=value && value<=max && *max<=1000.);
    }
    matches!(
        (channel, default),
        (Channel::Text, Value::Text(_))
            | (Channel::LayerOpacity | Channel::Rotation, Value::Slider { .. })
            | (Channel::Color | Channel::FillSource { .. }, Value::Rgba(_))
            | (Channel::Only | Channel::CheckboxSource { .. }, Value::Checkbox(_))
            | (Channel::Opacity, Value::Slider { min: Some(0.), max: Some(100.), .. })
    )
}

pub(super) struct Panel {
    pub links: Links,
    pub allow_style_match: bool,
}

/// A rejected strict panel path. The two ordinals refer to different orders.
/// Only structural indices and closed vocabulary labels leave the reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PanelPathIssue {
    /// Zero-based row within the selected panel.
    pub row: usize,
    /// Zero-based index into the flat template item list.
    pub item: usize,
    pub reason: &'static str,
    pub family: &'static str,
    /// Zero-based effect slot, when bounded and recognized.
    pub slot: Option<usize>,
    /// One-based parameter within a recognized effect.
    pub parameter: Option<usize>,
    /// The partial panel reader linked this row. Independent point recovery
    /// and final composition placement are outside this check.
    pub partial_bound: bool,
    pub partial_rejection: Option<&'static str>,
    /// First failure in strict panel validation. Earlier metadata or project
    /// errors may have prevented strict scene decoding from reaching the panel.
    pub first_strict: bool,
}

/// Examine panel paths independently of earlier strict decoding failures.
/// Returns at most 512 rows in source order, or None without a unique panel.
pub fn panel_path_issues(report: &crate::ReadReport) -> Option<Vec<PanelPathIssue>> {
    let source = &report.template;
    let crate::Project::Aep { bytes, .. } = source.project.as_ref()? else { return None };
    if source.kind != crate::Kind::AfterEffects || bytes.len() > 16 << 20 || source.items.len() > 512 {
        return None;
    }
    let file = craft_aep::parse_with_limits(bytes, craft_aep::Limits { max_depth: 48, max_chunks: 100_000 }).ok()?;
    let project = craft_aep::Project::new(&file)?;
    let (root, _) = super::graph::index(&project, source)?;
    let item = project.all_items().into_iter().find(|i| i.id() == Some(root) && i.comp().is_some())?;
    let mut issues = Vec::new();
    read_panel(item.chunk(), source, true, Some(&mut issues)).ok()?;
    Some(issues)
}

impl PanelPathIssue {
    fn classify(&mut self, bytes: &[u8]) -> &'static str {
        if bytes.len() > 4096 {
            return "path_limit";
        }
        let Ok(json) = crate::json::parse(bytes) else { return "invalid_json" };
        let Some(path) = json.as_object() else { return "invalid_structure" };
        let part = |k: &str| {
            let value = path.get(k)?;
            Some((value.get("matchName")?.as_str()?, value.get("index")?.as_u64()?))
        };
        let (Some((group, index)), Some((target, slot))) = (part("0"), part("1")) else { return "invalid_segment" };
        if index != u64::from(u32::MAX) {
            return "invalid_group_index";
        }
        match group {
            "ADBE Transform Group" => {
                self.family = "transform";
                if point_path(bytes) == Some(PointPath::Position) {
                    self.family = "position";
                    return "separate_point_check";
                }
                return "unsupported_transform";
            }
            "ADBE Text Properties" => {
                self.family = "text";
                return "unsupported_text";
            }
            "ADBE Effect Parade" => {}
            _ => return "unsupported_group",
        }
        self.family = match target {
            "ADBE Point Control" => "point",
            "ADBE Checkbox Control" => "checkbox",
            "ADBE Slider Control" => "slider",
            "ADBE Angle Control" => "angle",
            "ADBE Color Control" => "color",
            "ADBE Fill" => "fill",
            "ADBE Ramp" => "ramp",
            "ADBE Tritone" => "tritone",
            "ADBE Drop Shadow" => "shadow",
            _ => return "unsupported_effect",
        };
        if slot >= 128 {
            return "effect_slot_limit";
        }
        self.slot = Some(slot as usize);
        if path.len() != 3 {
            return "unsupported_depth";
        }
        let Some((_, parameter)) = part("2") else { return "invalid_segment" };
        if (1..=128).contains(&parameter) {
            self.parameter = Some(parameter as usize);
        }
        if matches!(channel(bytes), Some(Channel::FillSource { .. } | Channel::CheckboxSource { .. })) {
            "partial_only"
        } else if matches!(point_path(bytes), Some(PointPath::Effect(_))) {
            "separate_point_check"
        } else if matches!(self.family, "angle" | "slider") {
            "unsupported_channel"
        } else if self.family == "shadow" && slot != 0 {
            "unsupported_shadow_slot"
        } else {
            "unsupported_parameter"
        }
    }

    fn describe(&mut self, c: Node<'_, '_>) -> &'static str {
        let Some(property) = c.child_list(b"CPrp") else { return "missing_property" };
        let mut paths = property.children().filter(|n| n.is(b"Utf8"));
        let Some(bytes) = paths.next().and_then(|n| n.bytes()) else { return "missing_path" };
        if paths.next().is_some() {
            return "multiple_paths";
        }
        self.classify(bytes)
    }
}

pub(super) fn read(file: Node<'_, '_>, source: &Template, partial: bool) -> Result<Panel, R> {
    read_panel(file, source, partial, None)
}

fn read_panel(file: Node<'_, '_>, source: &Template, partial: bool, mut diagnostics: Option<&mut Vec<PanelPathIssue>>) -> Result<Panel, R> {
    if source.items.len() > 512 {
        return Err(R::Panel);
    }
    // A malformed recent generation never authorizes using a stale panel.
    let mut chosen = None;
    for tag in [b"CIF3", b"CIF2", b"CIFO"] {
        let mut panels = file.children().filter(|n| n.is_list(tag));
        if let Some(p) = panels.next() {
            if panels.next().is_some() {
                return Err(R::PanelConflict);
            }
            chosen = Some((p, tag != b"CIF3"));
            break;
        }
    }
    let (panel, legacy) = chosen.ok_or(R::PanelMissing)?;
    let items = source.items.iter().enumerate().map(|(n, i)| (i.id.as_str(), (n, i))).collect::<HashMap<_, _>>();
    if items.len() != source.items.len() {
        return Err(R::PanelConflict);
    }
    let mut rows = Vec::new();
    let mut ids = HashMap::new();
    let mut targets = HashMap::new();
    for c in panel.children().filter(|v| v.is_list(b"CCtl")) {
        if rows.len() >= 512 {
            return Err(R::Panel);
        }
        let id = c.child(b"Utf8").and_then(|n| n.bytes()).filter(|s| !s.is_empty() && s.len() <= 1024).and_then(|s| std::str::from_utf8(s).ok());
        if let Some(id) = id {
            *ids.entry(id).or_insert(0usize) += 1;
        }
        let dest = target(c);
        if let Ok(t) = dest {
            *targets.entry(t).or_insert(0usize) += 1;
        }
        rows.push((c, id, dest));
    }
    let mut result = Links::new();
    let mut allow_style_match = legacy || crate::definition::legacy(&source.api_version);
    let mut strict_ok = true;
    for (row, (c, id, dest)) in rows.into_iter().enumerate() {
        let checked = |partial: bool| {
            let id = id.ok_or(R::PanelId)?;
            let (_, item) = items.get(id).ok_or(R::PanelId)?;
            if ids.get(id) != Some(&1) {
                return Err(R::PanelConflict);
            }
            if number(c, b"CTyp").map(i64::from) != Some(item.client_type) || item.hidden {
                return Err(R::PanelType);
            }
            if matches!(item.role, Role::Group { .. } | Role::Comment(_)) {
                if c.child_list(b"CPrp").is_some() {
                    return Err(R::PanelTarget);
                }
                return Ok(None);
            }
            let t = dest?;
            if !partial && matches!(t.channel, Channel::FillSource { .. } | Channel::CheckboxSource { .. }) {
                return Err(R::PanelPath);
            }
            if targets.get(&t) != Some(&1) {
                return Err(R::PanelConflict);
            }
            if !compatible(&item.role, t.channel) {
                return Err(R::PanelType);
            }
            Ok(Some((id, t)))
        };
        let verdict = checked(partial);
        if let Some(issues) = diagnostics.as_deref_mut() {
            let strict = checked(false);
            if matches!(strict, Err(R::PanelPath))
                && let Some(&(item, _)) = id.and_then(|id| items.get(id))
            {
                let mut issue = PanelPathIssue {
                    row,
                    item,
                    reason: "",
                    family: "unknown",
                    slot: None,
                    parameter: None,
                    partial_bound: matches!(verdict, Ok(Some(_))),
                    partial_rejection: verdict.err().map(R::code),
                    first_strict: strict_ok,
                };
                issue.reason = issue.describe(c);
                issues.push(issue);
            }
            strict_ok &= strict.is_ok();
        }
        match verdict {
            Ok(Some((id, t))) => {
                allow_style_match &= t.channel != Channel::Text;
                result.insert(id.to_owned(), t);
            }
            Ok(None) => {}
            Err(_) if partial => allow_style_match = false,
            Err(reason) => return Err(reason),
        }
    }
    // T1's older panels retain every editable ID, but omit its group rows.
    if !partial && source.items.iter().any(|i| !ids.contains_key(i.id.as_str()) && !(legacy && matches!(i.role, Role::Group { .. }))) {
        return Err(R::PanelId);
    }
    Ok(Panel { links: result, allow_style_match })
}

// Recover a published point only through its unique panel row and destination.
// A point's parameter units are relative to the owner's source, not the comp.
#[derive(Debug, PartialEq)]
enum PointPath {
    Effect(usize),
    Position,
}

fn point_path(bytes: &[u8]) -> Option<PointPath> {
    if bytes.len() > 4096 {
        return None;
    }
    let json = crate::json::parse(bytes).ok()?;
    let path = json.as_object()?;
    let part = |k: &str| {
        let v = path.get(k)?;
        Some((v.get("matchName")?.as_str()?, v.get("index")?.as_u64()?))
    };
    const GROUP: u64 = u32::MAX as u64;
    match (path.len(), part("0")?, part("1")?) {
        (2, ("ADBE Transform Group", GROUP), ("ADBE Position", GROUP)) => Some(PointPath::Position),
        (3, ("ADBE Effect Parade", GROUP), ("ADBE Point Control", s)) if s < 128 && part("2")? == ("ADBE Point Control-0001", 1) => {
            Some(PointPath::Effect(s as usize))
        }
        _ => None,
    }
}

/// Resolve a single unknown published field if it points directly to a static
/// position or point effect. This does not establish the driven layers.
pub fn published_point(report: &crate::ReadReport) -> Option<(&str, [f64; 2])> {
    let t = &report.template;
    let crate::Project::Aep { bytes, .. } = t.project.as_ref()? else { return None };
    if t.kind != crate::Kind::AfterEffects || bytes.len() > 16 << 20 || t.items.len() > 512 {
        return None;
    }
    let mut fields = t.items.iter().filter(|i| !i.hidden && matches!(i.role, Role::Unknown));
    let item = fields.next()?;
    if fields.next().is_some() || item.id.is_empty() || t.items.iter().filter(|i| i.id == item.id).count() != 1 {
        return None;
    }
    let file = craft_aep::parse_with_limits(bytes, craft_aep::Limits { max_depth: 48, max_chunks: 100_000 }).ok()?;
    let project = craft_aep::Project::new(&file)?;
    let (id, comps) = super::graph::index(&project, t)?;
    let root = project.all_items().into_iter().find(|i| i.id() == Some(id) && i.comp().is_some())?.chunk();
    let tag = [b"CIF3", b"CIF2", b"CIFO"].into_iter().find(|tag| root.child_list(tag).is_some())?;
    let mut panels = root.children().filter(|n| n.is_list(tag));
    let panel = panels.next()?;
    if panels.next().is_some() {
        return None;
    }
    let mut rows = panel.children().filter(|v| v.is_list(b"CCtl") && v.child(b"Utf8").and_then(|x| x.bytes()) == Some(item.id.as_bytes()));
    let c = rows.next()?;
    if rows.next().is_some()
        || number(c, b"CprC")? != 1
        || i64::from(number(c, b"CTyp")?) != item.client_type
        || c.children().filter(|n| n.is(b"Utf8")).count() != 1
    {
        return None;
    }
    let mut targets = c.children().filter(|n| n.is_list(b"CPrp"));
    let p = targets.next()?;
    let mut paths = p.children().filter(|n| n.is(b"Utf8"));
    let path = point_path(paths.next()?.bytes()?)?;
    if paths.next().is_some() || targets.next().is_some() {
        return None;
    }
    let comp = comps.get(&number(p, b"CCId")?)?;
    let lid = number(p, b"CLId")?;
    let mut owners = comp.layers().filter(|l| l.header().is_some_and(|h| h.id == lid));
    let layer = owners.next()?;
    if owners.next().is_some() {
        return None;
    }
    let point = match path {
        PointPath::Effect(slot) => {
            let effects = layer.effects();
            let effect = effects.get(slot)?;
            if effect.match_name() != "ADBE Point Control" {
                return None;
            }
            let fields = project.effect_params(effect);
            let mut matching =
                fields.iter().filter(|f| f.index == 1 && f.kind == craft_aep::ParamKind::Point && f.match_name == "ADBE Point Control-0001");
            let f = matching.next()?;
            if matching.next().is_some() || f.is_animated() || f.stored().is_some_and(|p| p.expression_enabled() == Some(true)) {
                return None;
            }
            let (w, h) = project.layer_source_size(&layer)?;
            if w == 0 || h == 0 {
                return None;
            }
            f.point_px(w.into(), h.into())?
        }
        PointPath::Position => {
            let props = layer.properties()?;
            if ["ADBE Position_0", "ADBE Position_1"].iter().any(|k| props.find(&["ADBE Transform Group", k]).is_some()) {
                return None;
            }
            let craft_aep::PropNode::Property(pr) = props.find(&["ADBE Transform Group", "ADBE Position"])? else { return None };
            if pr.is_animated() || pr.expression_enabled() == Some(true) {
                return None;
            }
            let v = pr.static_value()?;
            [*v.first()?, *v.get(1)?]
        }
    };
    point.iter().all(|n| n.abs() <= 100_000.).then_some((item.id.as_str(), point))
}

#[test]
fn point_targets_require_exact_channel_and_slot() {
    let s = r#"{"0":{"matchName":"ADBE Effect Parade","index":4294967295},"1":{"matchName":"ADBE Point Control","index":3},"2":{"matchName":"ADBE Point Control-0001","index":1}}"#;
    assert_eq!(point_path(s.as_bytes()), Some(PointPath::Effect(3)));
    assert!(point_path(s.replace("0001", "0002").as_bytes()).is_none());
    assert!(point_path(s.replace(":3}", ":128}").as_bytes()).is_none());
    assert!(point_path(s.replace("Point Control", "Slider Control").as_bytes()).is_none());
}

#[cfg(test)]
mod tests {
    use super::*;

    // Minimal in-memory tree with independently ordered control and panel rows.
    fn chunk(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut bytes = tag.to_vec();
        bytes.extend((payload.len() as u32).to_be_bytes());
        bytes.extend_from_slice(payload);
        if !payload.len().is_multiple_of(2) {
            bytes.push(0);
        }
        bytes
    }

    fn synthetic_row(id: &str, path: &str) -> Vec<u8> {
        let mut prop = b"CPrp".to_vec();
        prop.extend(chunk(b"Utf8", path.as_bytes()));
        for tag in [b"CCId", b"CLId"] {
            prop.extend(chunk(tag, &1_u32.to_be_bytes()));
        }
        let mut row = b"CCtl".to_vec();
        row.extend(chunk(b"Utf8", id.as_bytes()));
        for tag in [b"CprC", b"CTyp"] {
            row.extend(chunk(tag, &1_u32.to_be_bytes()));
        }
        row.extend(chunk(b"LIST", &prop));
        chunk(b"LIST", &row)
    }

    #[test]
    fn path_diagnostics_follow_strict_order_and_report_actual_partial_links() -> Result<(), &'static str> {
        let paint = r#"{"0":{"matchName":"ADBE Effect Parade","index":4294967295},"1":{"matchName":"ADBE Color Control","index":4},"2":{"matchName":"ADBE Color Control-0001","index":1}}"#;
        let point = paint.replace("Color Control", "Point Control");
        let mut panel = b"CIF3".to_vec();
        panel.extend(synthetic_row("private-a", paint));
        panel.extend(synthetic_row("private-b", &point));
        panel.extend(synthetic_row("private-c", &paint.replace("Color Control", "private-name")));
        let mut root = b"Item".to_vec();
        root.extend(chunk(b"LIST", &panel));
        let mut body = b"Egg!".to_vec();
        body.extend(chunk(b"LIST", &root));
        let data = chunk(b"RIFX", &body);
        let file = craft_aep::TreeIndex::parse(&data).map_err(|_| "tree")?;
        let c = file.list(b"Item").ok_or("root")?;
        let item = |id: &str, source_index, role| crate::Item {
            id: id.into(),
            label: String::new(),
            source_index,
            group_id: None,
            hidden: false,
            client_type: 1,
            role,
        };
        let mut source = Template {
            package: std::sync::Arc::from([]),
            capsule_id: String::new(),
            api_version: "1.0".into(),
            name: String::new(),
            locale: None,
            kind: crate::Kind::AfterEffects,
            duration: None,
            frame: None,
            items: vec![
                item("private-b", 0, Role::Unknown),
                item("private-a", 1, Role::Editable { default: Value::Rgba([0.; 4]), font: None }),
                item("private-c", 2, Role::Unknown),
            ],
            fonts: vec![],
            embedded_fonts: vec![],
            effects: vec![],
            thumbnail_png: None,
            preview_mp4: None,
            project: None,
        };
        assert!(matches!(read(c, &source, false), Err(R::PanelPath)));
        let direct = read(c, &source, true).map_err(R::code)?;
        let mut issues = Vec::new();
        let measured = read_panel(c, &source, true, Some(&mut issues)).map_err(R::code)?;
        assert_eq!(measured.links, direct.links);
        assert_eq!(measured.allow_style_match, direct.allow_style_match);
        assert_eq!(issues.len(), 3);
        let first = issues[0];
        assert_eq!((first.row, first.item, first.family, first.reason), (0, 1, "color", "partial_only"));
        assert_eq!((first.slot, first.parameter), (Some(4), Some(1)));
        assert!(first.partial_bound && first.first_strict && first.partial_rejection.is_none());
        assert_eq!(issues[1].reason, "separate_point_check");
        assert_eq!(issues[1].partial_rejection, Some("panel_path"));
        assert!(!issues[1].partial_bound && !issues[1].first_strict);
        assert_eq!(issues[2].reason, "unsupported_effect");
        assert!(!format!("{issues:?}").contains("private"));

        // The earlier type failure takes precedence over the later path.
        source.items[1].hidden = true;
        issues.clear();
        assert!(matches!(read(c, &source, false), Err(R::PanelType)));
        read_panel(c, &source, true, Some(&mut issues)).map_err(R::code)?;
        assert_eq!(issues.len(), 2);
        assert!(issues.iter().all(|v| !v.first_strict));
        Ok(())
    }

    #[test]
    fn color_controls_retain_effect_slot_and_reject_mismatched_parameter() {
        let src = r#"{"0":{"matchName":"ADBE Effect Parade","index":4294967295},"1":{"matchName":"ADBE Color Control","index":4},"2":{"matchName":"ADBE Color Control-0001","index":1}}"#;
        assert_eq!(channel(src.as_bytes()), Some(Channel::FillSource { effect: 4, parameter: 1 }));
        let gate = src.replace("Color Control", "Checkbox Control");
        assert_eq!(channel(gate.as_bytes()), Some(Channel::CheckboxSource { effect: 4 }));
        assert_eq!(channel(gate.replace("0001", "0002").as_bytes()), None);
        let tritone = src.replace("Color Control", "Tritone");
        assert_eq!(channel(tritone.as_bytes()), Some(Channel::FillSource { effect: 4, parameter: 1 }));
        assert_eq!(channel(tritone.replace("0001", "0002").as_bytes()), None);
        assert_eq!(channel(src.replace("0001", "0002").as_bytes()), None);
        assert_eq!(channel(src.replace(":4}", ":128}").as_bytes()), None);
    }
    #[test]
    fn shadow_controls_require_exact_effect_and_parameter_indices() {
        let path=br#"{"0":{"matchName":"ADBE Effect Parade","index":4294967295},"1":{"matchName":"ADBE Drop Shadow","index":0},"2":{"matchName":"ADBE Drop Shadow-0004","index":4}}"#;
        assert_eq!(channel(path), Some(Channel::ShadowDistance));
        let text = String::from_utf8_lossy(path);
        assert_eq!(channel(text.replace("0004", "0005").as_bytes()), None);
        assert_eq!(channel(text.replace("0004", "0005").replace(":4}", ":5}").as_bytes()), Some(Channel::ShadowSoftness));
    }
}
