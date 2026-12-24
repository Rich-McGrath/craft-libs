use crate::definition::{localized, required, strings};
use crate::{Context, IssueCode, Item, Kind, ReadError, Role, TextStyle, Value};
use serde_json::Value as Json;
use std::collections::{HashMap, HashSet};

const STYLE: &str = "capPropFontEdit capPropFontFauxStyleEdit capPropFontSizeEdit fontEditValue fontFSAllCapsValue fontFSBoldValue fontFSItalicValue fontFSSmallCapsValue fontSizeEditValue";
const PARAM: &str = "capPropAnimatable capPropDecimals capPropDefault capPropFontEdit capPropFontFauxStyleEdit capPropFontSizeEdit capPropGroupExpanded capPropMatchName capPropMax capPropMin capPropTextRunCount capPropType capPropUIName fontEditValue fontFSAllCapsValue fontFSBoldValue fontFSItalicValue fontFSSmallCapsValue fontSizeEditValue fontTextRunLength textEditValue";
const FIELDS: &str = "alternateRectInfo canAnimate fonteditinfo groupexpanded hidden id max min type uiName uiSuffix uiToolTip value";

pub(super) fn items(list: &Json, params: &Json, kind: &Kind, locale: &str, ctx: &mut Context) -> Result<Vec<Item>, ReadError> {
    let controls = list.as_array().ok_or(ReadError::InvalidDefinition)?;
    let mut lookup = HashMap::new();
    let limit = ctx.limits.items as usize;
    if controls.len() > limit {
        return Err(ReadError::LimitExceeded);
    }
    if let Some(records) = params.as_array() {
        if records.len() > limit {
            return Err(ReadError::LimitExceeded);
        }
        for record in records {
            ctx.fields(record, PARAM, None, "capParams");
            let id = required(&record["capPropMatchName"])?;
            if lookup.insert(id, record).is_some() {
                return Err(ReadError::AmbiguousIdentity);
            }
        }
    } else {
        ctx.issue(IssueCode::MissingMetadata, None, "capParams");
    }
    let mut ids = HashSet::new();
    let mut result = Vec::new();
    for (i, control) in controls.iter().enumerate() {
        let id = required(&control["id"])?;
        if id.len() > 1024 {
            return Err(ReadError::LimitExceeded);
        }
        if !ids.insert(id) {
            return Err(ReadError::AmbiguousIdentity);
        }
        let param = lookup.remove(id);
        let source_index = i as u32;
        let index = Some(source_index);
        ctx.fields(control, FIELDS, index, "clientControls");
        if matches!(kind, Kind::AfterEffects) && param.is_none() {
            ctx.issue(IssueCode::MissingMetadata, index, "capParams");
        }
        if let (Some(a), Some(b)) = (control["canAnimate"].as_bool(), param.and_then(|p| p["capPropAnimatable"].as_bool()))
            && a != b
        {
            ctx.issue(IssueCode::FlagConflict, index, "canAnimate");
        }
        let label = localized(&control["uiName"], locale, index, ctx).ok_or(ReadError::InvalidDefinition)?.to_owned();
        let client_type = control["type"].as_i64().ok_or(ReadError::InvalidDefinition)?;
        let hidden = match control.get("hidden") {
            None => false,
            Some(v) => v.as_bool().ok_or(ReadError::InvalidDefinition)?,
        };
        let mut item = Item { id: id.to_owned(), source_index, label, group_id: None, client_type, hidden, role: Role::Unknown };
        let cap_type = param.map(|p| p["capPropType"].as_i64().ok_or(ReadError::InvalidDefinition)).transpose()?;
        if let Some(role) = classify(control, &item, kind, cap_type, locale, ctx) {
            item.role = role;
        } else {
            ctx.issue(IssueCode::UnknownControl, index, "clientControls");
        }
        result.push(item);
    }
    if !lookup.is_empty() {
        ctx.issue(IssueCode::UnknownControl, None, "capParams");
    }
    resolve(&mut result, ctx);
    Ok(result)
}

fn classify(control: &Json, item: &Item, kind: &Kind, cap_type: Option<i64>, locale: &str, ctx: &mut Context) -> Option<Role> {
    let value = &control["value"];
    let index = Some(item.source_index);
    // T4 and T2 both use 8. Check author, visibility and supporting metadata.
    match (kind, item.client_type, cap_type) {
        (Kind::AfterEffects, 8, Some(4)) if !item.hidden => Some(Role::Comment(localized(value, locale, index, ctx)?.to_owned())),
        (Kind::Premiere, 8, None) if item.hidden => Some(Role::NativeLayerName(localized(value, locale, index, ctx)?.to_owned())),
        (Kind::AfterEffects, 10, Some(8) | None) => Some(Role::Group { member_ids: strings(value)? }),
        (Kind::AfterEffects, 6, Some(0) | None) | (Kind::Premiere, 6, None) => {
            let default = Value::Text(value.as_str().or_else(|| localized(value, locale, index, ctx))?.to_owned());
            let style = &control["fonteditinfo"];
            ctx.fields(style, STYLE, index, "fonteditinfo");
            let face = required(&style["fontEditValue"]).ok().map(str::to_owned);
            let size_px = style["fontSizeEditValue"].as_f64().filter(|n| *n > 0.);
            let edit_face = style["capPropFontEdit"] == true;
            let edit_size = style["capPropFontSizeEdit"] == true;
            let edit_faux = style["capPropFontFauxStyleEdit"] == true;
            let font = (face.is_some() || size_px.is_some() || edit_face || edit_size || edit_faux).then_some(TextStyle {
                face,
                size_px,
                edit_face,
                edit_size,
                edit_faux,
            });
            Some(Role::Editable { default, font })
        }
        (Kind::AfterEffects, _, _) => Some(Role::Editable { default: typed(control, item.client_type, cap_type)?, font: None }),
        _ => None,
    }
}

// Type pairs are observed on T1. Never use a local parameter type as a client type.
fn typed(control: &Json, tag: i64, cap_type: Option<i64>) -> Option<Value> {
    let v = &control["value"];
    match (tag, cap_type) {
        (1, Some(2) | None) => Some(Value::Checkbox(v.as_bool()?)),
        (2, Some(1) | None) => {
            let value = v.as_f64()?;
            let min = match control.get("min") {
                Some(n) => Some(n.as_f64()?),
                None => None,
            };
            let max = match control.get("max") {
                Some(n) => Some(n.as_f64()?),
                None => None,
            };
            if min.is_some_and(|n| n > value) || max.is_some_and(|n| n < value) {
                return None;
            }
            Some(Value::Slider { value, min, max })
        }
        (4, Some(3) | None) => {
            let components = v.as_array()?;
            if components.len() != 4 {
                return None;
            }
            let mut rgba = [0.; 4];
            for (dst, part) in rgba.iter_mut().zip(components) {
                *dst = part.as_f64().filter(|v| (0.0..=1.0).contains(v))?;
            }
            Some(Value::Rgba(rgba))
        }
        _ if v.as_array().is_some_and(|a| a.len() == 2) => {
            let pair = [v[0].as_f64()?, v[1].as_f64()?];
            pair.iter().all(|x| x.abs() <= 100000.).then_some(Value::Pair(pair))
        }
        _ => None,
    }
}

fn resolve(items: &mut [Item], ctx: &mut Context) {
    let positions: HashMap<_, _> = items.iter().enumerate().map(|(i, item)| (item.id.as_str(), i)).collect();
    let mut parents = vec![None; items.len()];
    let mut ambiguous = HashSet::new();
    for group in items.iter() {
        let Role::Group { member_ids } = &group.role else {
            continue;
        };
        let index = Some(group.source_index);
        let mut previous = None;
        for member in member_ids {
            let Some(&i) = positions.get(member.as_str()) else {
                ctx.issue(IssueCode::GroupConflict, index, "value");
                continue;
            };
            // Tier 1 only demonstrates flat groups. Reject all group-to-group
            // edges (including cycles) without recursion or order-dependent repair.
            if matches!(items[i].role, Role::Group { .. }) || parents[i].is_some() {
                ambiguous.insert(i);
                ctx.issue(IssueCode::GroupConflict, index, "value");
                continue;
            }
            if previous.is_some_and(|p| p > i) {
                ctx.issue(IssueCode::OrderUnverified, index, "value");
            }
            previous = Some(i);
            parents[i] = Some(group.id.clone());
        }
    }
    for (i, (item, parent)) in items.iter_mut().zip(parents).enumerate() {
        if !ambiguous.contains(&i) {
            item.group_id = parent;
        }
    }
}
