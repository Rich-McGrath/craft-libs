//! Recognize one direct Source Text reference, never evaluate source code.
use super::{Channel, Target, graph};
use craft_aep::{Layer, LayerType};

#[derive(Debug, PartialEq)]
enum Selector<'a> {
    Name(&'a str),
    Index(usize),
}

fn quoted(s: &str) -> Option<(&str, &str)> {
    let q = s.chars().next()?;
    if !matches!(q, '"' | '\'') {
        return None;
    }
    let (name, rest) = s[1..].split_once(q)?;
    if name.is_empty() || name.len() > 256 || name.contains('\\') || name.chars().any(char::is_control) {
        return None;
    }
    Some((name, rest.trim_ascii_start()))
}

fn reference(raw: &[u8]) -> Option<(Option<&str>, Selector<'_>)> {
    if raw.len() > 1024 {
        return None;
    }
    let text = std::str::from_utf8(raw).ok()?.trim_ascii();
    let text = text.strip_suffix(';').unwrap_or(text).trim_ascii_end();
    let (comp, rest) = if let Some(rest) = text.strip_prefix("thisComp") {
        (None, rest)
    } else {
        let (comp, rest) = quoted(text.strip_prefix("comp(")?.trim_ascii_start())?;
        (Some(comp), rest.strip_prefix(')')?)
    };
    let rest = rest.strip_suffix(".toString()").unwrap_or(rest);
    let rest = rest.strip_suffix(".value").unwrap_or(rest);
    let layer = rest.strip_prefix(".layer(")?;
    let arg = layer.strip_suffix(").text.sourceText").or_else(|| layer.strip_suffix(").text(\"Source Text\")"))?.trim_ascii();
    let layer = if arg.starts_with(['"', '\'']) {
        let (name, tail) = quoted(arg)?;
        if !tail.is_empty() {
            return None;
        }
        Selector::Name(name)
    } else {
        if arg.starts_with('0') || !arg.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n = arg.parse().ok()?;
        if !(1..=128).contains(&n) {
            return None;
        }
        Selector::Index(n)
    };
    Some((comp, layer))
}

fn expression<'a>(layer: Layer<'a, '_>) -> Option<&'a [u8]> {
    let p = layer.source_text_property()?;
    let flags = p.expression_flags()?;
    if p.is_animated() || flags.byte_120 != 1 || flags.byte_119 != 0 || layer.text_document_count() != 1 {
        return None;
    }
    let mut fields = p.chunk().children().filter(|n| n.is(b"Utf8"));
    let raw = fields.next()?.bytes()?;
    fields.next().is_none().then_some(raw)
}

pub(super) fn resolve(comps: &graph::Index<'_, '_>, root: u32, source: Target, case: &mut Option<&'static str>) -> Result<Vec<Target>, &'static str> {
    let src = comps.get(&source.composition).ok_or("target")?;
    let mut rows = src.layers().enumerate().filter(|(_, l)| l.header().is_some_and(|h| h.id == source.layer));
    let (idx, controller) = rows.next().ok_or("target")?;
    let header = controller.header().ok_or("layer_header")?;
    if rows.next().is_some() || header.layer_type != LayerType::Text || (header.is_enabled() && !header.is_guide()) {
        return Err("target");
    }
    let p = controller.source_text_property().ok_or("controller_property")?;
    if p.is_animated() || controller.text_document_count() != 1 {
        return Err("controller_keyframes");
    }
    if p.chunk().child(b"Utf8").is_some() || p.expression_flags().is_some_and(|f| f.byte_120 == 1) {
        let flags = p.expression_flags().ok_or("controller_flags")?;
        if flags.byte_120 != 1 || flags.byte_119 > 1 {
            return Err("controller_flags");
        }
        if !flags.disabled() {
            let text = expression(controller).and_then(super::formula::body).ok_or("controller_expression")?;
            if !matches!(text, "value" | "value.toString()") {
                *case = Some(if matches!(text, "value.toUpperCase()" | "value.toString().toUpperCase()") {
                    "controller_uppercase"
                } else if text.contains(".toUpperCase(") {
                    "controller_uppercase_expression"
                } else if text.contains(".toLowerCase(") {
                    "controller_lowercase_expression"
                } else {
                    return Err("controller_expression");
                });
            }
        }
    }
    let comp_name = src.name().filter(|name| comps.values().filter(|c| c.name().as_ref() == Some(name)).count() == 1);
    let name = controller.name().filter(|name| src.layers().filter(|l| l.name().as_ref() == Some(name)).count() == 1);
    let mut found = Vec::new();
    let mut count = 0;
    for (&cid, c) in comps {
        for l in c.layers() {
            count += 1;
            if count > 1024 {
                return Err("layer_limit");
            }
            let h = l.header().ok_or("layer_header")?;
            if h.layer_type != LayerType::Text || !h.is_enabled() || h.is_guide() {
                continue;
            }
            let Some((comp, selector)) = expression(l).and_then(reference) else { continue };
            let same_comp = match comp {
                Some(label) => comp_name.as_deref() == Some(label),
                None => cid == source.composition,
            };
            let same_layer = match selector {
                Selector::Name(label) => name.as_deref() == Some(label),
                Selector::Index(i) => idx + 1 == i,
            };
            if !same_comp || !same_layer {
                continue;
            }
            let visible = Target { composition: cid, layer: h.id, channel: Channel::Text };
            match graph::routes(comps, root, &visible) {
                Err("unreachable_source" | "hidden_source") => continue,
                Err(reason) => return Err(reason),
                Ok(_) => {}
            }
            if found.len() >= 16 || found.contains(&visible) {
                return Err("dependent_limit");
            }
            found.push(visible);
        }
    }
    if found.is_empty() { Err("hidden_without_link") } else { Ok(found) }
}

#[cfg(test)]
mod tests {
    use super::{Selector, reference};
    #[test]
    fn only_whole_direct_references() {
        assert_eq!(reference(br#"thisComp.layer("A").text.sourceText;"#), Some((None, Selector::Name("A"))));
        assert_eq!(reference(b"comp('B').layer(2).text.sourceText"), Some((Some("B"), Selector::Index(2))));
        assert_eq!(reference(b"thisComp.layer(1).text.sourceText.value"), Some((None, Selector::Index(1))));
        for bad in [
            "thisComp.layer(0).text.sourceText",
            "thisComp.layer(01).text.sourceText",
            "thisComp.layer(index).text.sourceText",
            "thisComp.layer(1).text.sourceText;call()",
            "thisComp.layer('A'+x).text.sourceText",
            "thisComp.layer(1).text.sourceText.value.foo",
        ] {
            assert!(reference(bad.as_bytes()).is_none());
        }
    }
}
