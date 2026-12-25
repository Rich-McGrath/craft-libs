//! T1 and T3: CIF3 contains CCtl entries with a source identifier and a
//! CPrp target. T4's comment and T1 groups intentionally have no target.
use super::{Channel, Target};
use crate::{Role, Template};
use craft_aep::Node;
use std::collections::HashMap;

fn number(c: Node<'_, '_>, id: &[u8; 4]) -> Option<u32> {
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
        (3, ("ADBE Effect Parade", GROUP), ("ADBE Drop Shadow", 0)) => match part("2")? {
            ("ADBE Drop Shadow-0001", 1) => Some(Channel::Color),
            ("ADBE Drop Shadow-0002", 2) => Some(Channel::Opacity),
            ("ADBE Drop Shadow-0006", 6) => Some(Channel::Only),
            _ => None,
        },
        _ => None,
    }
}
pub(super) fn read(file: Node<'_, '_>, source: &Template) -> Option<HashMap<String, Target>> {
    select(file, source, false)
}

pub(super) fn text(file: Node<'_, '_>, source: &Template) -> Option<HashMap<String, Target>> {
    select(file, source, true)
}

fn select(file: Node<'_, '_>, source: &Template, text_only: bool) -> Option<HashMap<String, Target>> {
    if source.items.len() > 512 {
        return None;
    }
    // T1-T4 contain multiple generations of the same panel. Never combine
    // generations or fall through from a malformed newer panel.
    let mut chosen = None;
    for tag in [b"CIF3", b"CIF2", b"CIFO"] {
        let mut panels = file.children().filter(|c| c.is_list(tag));
        if let Some(panel) = panels.next() {
            if panels.next().is_some() {
                return None;
            }
            chosen = Some(panel);
            break;
        }
    }
    let panel = chosen?;
    let mut items = source.items.iter().map(|v| (v.id.as_str(), v)).collect::<HashMap<_, _>>();
    let mut result = HashMap::new();
    for c in panel.children().filter(|v| v.is_list(b"CCtl")) {
        let id = std::str::from_utf8(c.child(b"Utf8")?.bytes()?).ok()?;
        let item = items.remove(id)?;
        if text_only && !matches!(item.role, Role::Editable { default: crate::Value::Text(_), .. }) {
            continue;
        }
        if item.client_type != i64::from(number(c, b"CTyp")?) || item.hidden {
            return None;
        }
        let mut props = c.children().filter(|x| x.is_list(b"CPrp"));
        if matches!(item.role, Role::Group { .. } | Role::Comment(_)) {
            if props.next().is_some() {
                return None;
            }
            continue;
        }
        let p = props.next()?;
        if props.next().is_some() || number(c, b"CprC")? != 1 {
            return None;
        }
        let layer = number(p, b"CLId")?;
        let mut paths = p.children().filter(|x| x.is(b"Utf8"));
        let channel = channel(paths.next()?.bytes()?)?;
        if text_only && channel != Channel::Text {
            return None;
        }
        let target = Target { composition: number(p, b"CCId")?, layer, channel };
        if paths.next().is_some() || result.values().any(|t| *t == target) {
            return None;
        }
        result.insert(id.into(), target);
    }
    (items.is_empty() || (text_only && !items.values().any(|i| matches!(i.role, Role::Editable { default: crate::Value::Text(_), .. }))))
        .then_some(result)
}
