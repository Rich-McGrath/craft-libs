//! Source-free diagnostics and constant layer-marker selectors.
//! Only layer-relative timestamps on a verified 1:1 stretch reach here.
use craft_aep::{Layer, Property};
const EMPTY: u16 = 1;
const RECORD: u16 = 2;
const ALIAS: u16 = 4;
const COUNT: u16 = 8;
const ACCESS: u16 = 16;
const DYNAMIC: u16 = 32;
const RANGE: u16 = 64;
const MEMBER: u16 = 128;
const INVALID: u16 = 256;
const RESOLVED: u16 = 512;
const UNMATCHED: u16 = 1024;
const LAYER_ALIAS: u16 = 2048;
const NAMES: [&str; 12] = [
    "marker_empty",
    "marker_record",
    "marker_alias",
    "marker_count",
    "marker_access",
    "marker_dynamic",
    "marker_range",
    "marker_member",
    "marker_syntax",
    "marker_resolved",
    "marker_unmatched",
    "marker_layer_alias",
];
pub(super) fn codes(bits: u16) -> impl Iterator<Item = &'static str> {
    NAMES.into_iter().enumerate().filter_map(move |(i, name)| (bits & (1 << i) != 0).then_some(name))
}
type Entry = (f64, Option<f64>);
fn read(layer: Layer<'_, '_>) -> Option<Vec<Entry>> {
    let Some(list) = layer.chunk().marker_list() else { return Some(vec![]) };
    let prop = Property::from_chunk(list.child_list(b"tdbs")?)?;
    let Some(keys) = prop.keys() else { return (!prop.is_animated() && !list.descendants().any(|(_, n)| n.is_list(b"Nmrd"))).then(Vec::new) };
    if keys.len() > 512
        || keys.keyframes().any(|k| k.kind() != craft_aep::KeyframeKind::Marker)
        || list.descendants().filter(|(_, n)| n.is_list(b"Nmrd")).count() != keys.len()
    {
        return None;
    }
    let h = layer.header()?;
    if h.start.den <= 0 || h.stretch_den == 0 || u32::try_from(h.stretch).ok() != Some(h.stretch_den) {
        return None;
    }
    let offset = h.start.num as f64 / h.start.den as f64;
    let mut result = Vec::new();
    for m in layer.markers() {
        let time = offset + m.seconds?;
        if !time.is_finite() || time.abs() > 100_000. || result.last().is_some_and(|(t, _)| *t >= time) {
            return None;
        }
        result.push((time, m.duration_seconds));
    }
    (result.len() == keys.len()).then_some(result)
}
pub(super) fn bind(s: &str, layer: Layer<'_, '_>, flags: &mut u16) -> Option<String> {
    let Some(keys) = read(layer) else {
        *flags |= RECORD;
        return None;
    };
    match replace(s, &keys, flags) {
        Some(out) => {
            if *flags & (COUNT | ACCESS) == 0 {
                *flags |= UNMATCHED;
            } else {
                *flags |= RESOLVED;
            }
            Some(out)
        }
        None => {
            *flags |= INVALID;
            None
        }
    }
}

fn name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && !s.as_bytes()[0].is_ascii_digit() && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}
fn assignment(s: &str) -> Option<(&str, &str)> {
    let (lhs, rhs) = s.split_once('=')?;
    let lhs = lhs.trim_ascii();
    let lhs = ["var ", "const ", "let "].iter().find_map(|p| lhs.strip_prefix(p)).unwrap_or(lhs).trim_ascii();
    name(lhs).then_some((lhs, rhs.trim_ascii()))
}

fn declaration<'a>(out: &mut String, tail: &'a str) -> Option<(String, &'a str)> {
    let tail = tail.trim_start_matches([' ', '\t']);
    let tail = if let Some(next) = tail.strip_prefix(';') {
        next
    } else if tail.starts_with(['\r', '\n']) && !tail.trim_ascii_start().starts_with(['.', '(', '[', '+', '-', '*', '/']) {
        tail.trim_start_matches(['\r', '\n'])
    } else {
        return None;
    };
    let pos = out.rfind([';', '\r', '\n']).map_or(0, |i| i + 1);
    let (id, value) = assignment(&out[pos..])?;
    if !value.is_empty() || out[..pos].contains(['{', '}']) || matches!(id, "thisLayer" | "thisComp" | "marker" | "time" | "value" | "thisProperty") {
        return None;
    }
    let id = id.to_owned();
    out.truncate(pos);
    Some((id, tail))
}

// Resolve a single, unconditional layer alias. Any assignment to it
// after its declaration invalidates the whole lookup.
fn layer_alias(mut s: &str, flags: &mut u16) -> Option<String> {
    if !s.is_ascii() || s.len() > 4096 {
        return None;
    }
    let mut out = String::new();
    let mut alias: Option<String> = None;
    while !s.is_empty() {
        let n = s.bytes().take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'$')).count();
        if n == 0 {
            let n = super::opaque_prefix(s)?.max(1);
            out.push_str(&s[..n]);
            s = &s[n..];
            continue;
        }
        let (word, tail) = s.split_at(n);
        if word == "thisLayer" && out.trim_ascii_end().ends_with('=') {
            *flags |= LAYER_ALIAS;
            if alias.is_some() {
                return None;
            }
            let (id, rest) = declaration(&mut out, tail)?;
            alias = Some(id);
            s = rest;
            continue;
        }
        if let Some(id) = alias.as_deref()
            && let Some(attr) = word.strip_prefix(id)
            && (attr.is_empty() || attr.starts_with('.'))
        {
            if attr.is_empty() || out.trim_ascii_end().ends_with('.') {
                return None;
            }
            out.push_str("thisLayer");
            out.push_str(attr);
        } else {
            out.push_str(word);
        }
        if out.len() > 4096 {
            return None;
        }
        s = tail;
    }
    Some(out)
}

fn selector(arg: &str, out: &str, alias: Option<&str>, n: usize, flags: &mut u16) -> Option<usize> {
    let count = arg.split_once(".numKeys").filter(|(v, _)| matches!(*v, "marker" | "thisLayer.marker") || Some(*v) == alias);
    let index = if let Some((_, tail)) = count {
        super::key_index(&format!("numKeys{tail}"), n)
    } else if arg.bytes().all(|b| b.is_ascii_digit()) {
        super::key_index(arg, n)
    } else {
        // Only a single preceding constant assignment is a valid alias.
        // The property's bare numKeys is distinct from marker.numKeys.
        let (id, subtract) = arg.split_once('-').map_or((arg, None), |(id, v)| (id.trim_ascii(), Some(v.trim_ascii())));
        if !name(id) {
            *flags |= DYNAMIC;
            return None;
        }
        let prefix = out.split(['{', '}']).next()?;
        let remainder = &out[prefix.len()..];
        if remainder.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').any(|w| w == id) && remainder.contains('=') {
            *flags |= DYNAMIC;
            return None;
        }
        let mut values = prefix.split([';', '\n', '\r']).filter_map(assignment).filter_map(|(k, v)| (k == id).then_some(v));
        let Some(v) = values.next() else {
            *flags |= DYNAMIC;
            return None;
        };
        if values.next().is_some() || !v.bytes().all(|c| c.is_ascii_digit()) {
            *flags |= DYNAMIC;
            return None;
        }
        let offset = if let Some(v) = subtract {
            if v.bytes().all(|b| b.is_ascii_digit()) && (v == "0" || !v.starts_with('0')) {
                v.parse::<usize>().ok()?
            } else {
                *flags |= DYNAMIC;
                return None;
            }
        } else {
            0
        };
        super::key_index(v, n).and_then(|i| i.checked_sub(offset))
    };
    if index.is_none() {
        *flags |= RANGE;
    }
    index
}
fn replace(input: &str, keys: &[Entry], flags: &mut u16) -> Option<String> {
    let canonical = layer_alias(input, flags)?;
    let mut s = canonical.as_str();
    if !s.is_ascii() || s.len() > 4096 {
        return None;
    }
    if keys.is_empty() {
        *flags |= EMPTY;
    }
    let mut out = String::new();
    let mut alias: Option<String> = None;
    let word = |v: u8| v.is_ascii_alphanumeric() || matches!(v, b'_' | b'.' | b'$');
    while !s.is_empty() {
        let n = s.bytes().take_while(|v| word(*v)).count();
        if n == 0 {
            let n = super::opaque_prefix(s)?.max(1);
            out.push_str(&s[..n]);
            s = &s[n..];
            continue;
        }
        let (token, tail) = s.split_at(n);
        let owner = ["thisLayer.marker", "marker"]
            .into_iter()
            .chain(alias.as_deref())
            .find(|owner| token == *owner || token.strip_prefix(owner).is_some_and(|tail| tail.starts_with('.')));
        let Some(owner) = owner else {
            out.push_str(token);
            s = tail;
            continue;
        };
        if out.trim_ascii_end().ends_with('.') {
            return None;
        }
        let member = &token[owner.len()..];
        match member {
            "" => {
                *flags |= ALIAS;
                if alias.is_some() {
                    return None;
                }
                let (id, rest) = declaration(&mut out, tail)?;
                alias = Some(id);
                s = rest;
                continue;
            }
            ".numKeys" => {
                *flags |= COUNT;
                out.push_str(&keys.len().to_string());
                s = tail;
            }
            ".key" => {
                *flags |= ACCESS;
                let (arg, tail) = tail.trim_ascii_start().strip_prefix('(')?.split_once(')')?;
                let i = selector(arg.trim_ascii(), &out, alias.as_deref(), keys.len(), flags)?;
                let (at, duration) = keys.get(i)?;
                let attr = tail.trim_ascii_start().strip_prefix('.')?.trim_ascii_start();
                let n = attr.bytes().take_while(|v| word(*v)).count();
                let v = match &attr[..n] {
                    "time" => *at,
                    "index" => (i + 1) as f64,
                    "duration" => duration.as_ref().copied()?,
                    _ => {
                        *flags |= MEMBER;
                        return None;
                    }
                };
                let value = format!("{v:.15}");
                out.push_str(value.trim_end_matches('0').trim_end_matches('.'));
                s = &attr[n..];
            }
            _ => {
                *flags |= MEMBER;
                return None;
            }
        }
        if out.len() > 4096 {
            return None;
        }
    }
    (out.len() <= 4096).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn marker_keys_have_explicit_alias_and_local_index_scopes() {
        let keys = [(0.25, Some(0.1)), (1., None), (1.75, Some(0.25))];
        let bind = |s| replace(s, &keys, &mut 0);
        assert_eq!(bind("thisLayer.marker.numKeys + marker.key(1).time").as_deref(), Some("3 + 0.25"));
        assert_eq!(bind("var m = thisLayer.marker; t=m.key(m.numKeys).time;").as_deref(), Some(" t=1.75;"));
        assert_eq!(bind("var L = thisLayer;var m=L.marker; if(m.numKeys>0){m.key(1).time;}").as_deref(), Some(" if(3>0){0.25;}"));
        assert_eq!(bind("L=thisLayer\nm=L.marker\nn=m.numKeys;if(n>0){m.key(n).time;}").as_deref(), Some("n=3;if(n>0){1.75;}"));
        assert_eq!(bind("L=thisLayer;L.marker.key(L.marker.numKeys).time+L.inPoint").as_deref(), Some("1.75+thisLayer.inPoint"));
        assert_eq!(bind("m=marker;n=m.numKeys;m.key(n-1).time").as_deref(), Some("n=3;1"));
        assert_eq!(bind("m=marker;n=m.numKeys;m.key(n).duration").as_deref(), Some("n=3;0.25"));
        assert_eq!(bind("marker.key(marker.numKeys - 1).index").as_deref(), Some("2"));
        assert_eq!(bind("other.marker.key(1).time").as_deref(), Some("other.marker.key(1).time"));
        assert_eq!(bind("'marker.key(1).time'").as_deref(), Some("'marker.key(1).time'"));
        for invalid in [
            "marker.key(0).time",
            "marker.key(4).time",
            "marker.key(index).time",
            "marker.key(2).duration",
            "marker.key(1).comment",
            "marker.key(1).time.bad",
            "m=marker;m=2;m.key(1).time",
        ] {
            assert!(bind(invalid).is_none(), "{invalid}");
        }
        let mut flags = 0;
        assert_eq!(replace("marker.numKeys", &[], &mut flags).as_deref(), Some("0"));
        assert_eq!(flags, EMPTY | COUNT);
        assert!(replace("marker.key(1).time", &[], &mut flags).is_none());
        assert_ne!(flags & RANGE, 0);
    }
}
