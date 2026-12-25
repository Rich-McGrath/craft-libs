//! Read a single decimal literal as data. No scripting engine, token
//! evaluation, identifier lookup or recovery from a partial match.
use craft_aep::{Layer, PropNode, Property};

fn decimal(raw: &[u8]) -> Option<f64> {
    if raw.len() > 32 {
        return None;
    }
    let s = std::str::from_utf8(raw).ok()?.trim_ascii();
    let magnitude = s.strip_prefix('-').unwrap_or(s);
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let whole = match magnitude.split_once('.') {
        Some((whole, fraction)) if digits(fraction) => whole,
        Some(_) => return None,
        None => magnitude,
    };
    if !digits(whole) || (whole.len() > 1 && whole.starts_with('0')) {
        return None;
    }
    s.parse::<f64>().ok().filter(|n| n.abs() <= 100_000.)
}

#[derive(Default, Debug)]
pub(super) struct Inspection {
    pub animated: usize,
    pub opacity: Option<f64>,
    pub rotation: Option<f64>,
}

pub(super) fn inspect(layer: Layer<'_, '_>, leaf: bool) -> Option<Inspection> {
    let mut result = Inspection::default();
    for (_, node) in layer.chunk().descendants().filter(|(_, node)| node.is_list(b"tdbs")) {
        let p = Property::from_chunk(node)?;
        result.animated += usize::from(p.is_animated());
        let mut sources = node.children().filter(|n| n.is(b"Utf8"));
        let Some(source) = sources.next() else {
            if p.expression_flags().is_some_and(|f| f.byte_120 == 1) {
                return None;
            }
            continue;
        };
        if !leaf
            || sources.next().is_some()
            || p.is_animated()
            || p.dims()? != 1
            || node.children().filter(|n| n.is(b"tdb4")).count() != 1
            || node.children().filter(|n| n.is(b"cdat")).count() != 1
        {
            return None;
        }
        let flags = p.expression_flags()?;
        // Expression28 has 76/77 both zero. Use the dedicated presence
        // and disable bytes together with exactly one source field.
        if flags.byte_120 != 1 || flags.byte_119 > 1 {
            return None;
        }
        let value = decimal(source.bytes()?)?;
        let is_target = |name| {
            let PropNode::Property(prop) = layer.properties()?.find(&["ADBE Transform Group", name])? else { return None };
            // Same node in the parsed file. Identical property values alone
            // cannot distinguish an effect from a transform channel.
            std::ptr::eq(node.as_chunk()?, prop.chunk().as_chunk()?).then_some(())
        };
        if is_target("ADBE Opacity").is_some() && (0.0..=100.).contains(&value) {
            if !flags.disabled() {
                result.opacity = Some(value);
            }
        } else if is_target("ADBE Rotate Z").is_some() {
            if !flags.disabled() {
                result.rotation = Some(value);
            }
        } else {
            return None;
        }
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    #[test]
    fn accept_only_a_complete_unambiguous_decimal() {
        assert_eq!(super::decimal(b"62.5"), Some(62.5));
        assert_eq!(super::decimal(b" -0.25\r\n"), Some(-0.25));
        for invalid in ["", "-", ".5", "1.", "01", "1.2.3", "1e2", "0x10", "NaN", "1+1", "value", "time", "20;0", "20\0", "20/* */", "100001"] {
            assert!(super::decimal(invalid.as_bytes()).is_none());
        }
        assert!(super::decimal(&[b'1'; 33]).is_none());
        assert!(super::decimal(&[0xff]).is_none());
    }
}
