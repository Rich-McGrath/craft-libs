//! Stop availability for shape gradient fills. See aep-format.md section 3.9
//! (241, 332) for omitted color stops.
//! Unverified custom stop records never fall through to a default.

use crate::{PropGroup, PropNode};

const COLORS: &str = "ADBE Vector Grad Colors";

/// Classify the stop property of an `ADBE Vector Graphic - G-Fill` group.
/// The caller supplies the fill group, not the enclosing vector contents.
/// A missing selection is distinct from a damaged or opaque record.
pub fn gradient_status(group: PropGroup<'_, '_>) -> &'static str {
    let mut found = false;
    let mut pending = false;
    let mut closed = false;
    for (i, child) in group.chunk().children().enumerate() {
        if i >= 256 || closed || child.is_opaque_list() {
            return "gradient_malformed";
        }
        if child.is(b"tdmn") {
            if pending {
                return "gradient_malformed";
            }
            // A truncated match name could hide an authored override and
            // incorrectly select the default. See aep-format.md, property tree.
            let Some(raw) = child.bytes().filter(|data| data.len() == 40) else { return "gradient_malformed" };
            let name = crate::bytes::until_nul(raw);
            if name.is_empty() || !name.is_ascii() || raw[name.len()..].iter().any(|&v| v != 0) {
                return "gradient_malformed";
            }
            if name == COLORS.as_bytes() && std::mem::replace(&mut found, true) {
                return "gradient_duplicate";
            }
            closed = name == b"ADBE Group End";
            pending = !closed;
        } else if child.is(&crate::LIST) {
            if !pending {
                return "gradient_malformed";
            }
            pending = false;
        } else if pending {
            return "gradient_malformed";
        }
    }
    if pending || !closed {
        return "gradient_malformed";
    }
    if !found {
        return "gradient_default";
    }
    match group.get(COLORS) {
        Some(PropNode::Property(v)) if v.is_animated() || v.expression_enabled() == Some(true) => "gradient_driven",
        Some(PropNode::Other(node)) if node.is_list(b"GCst") => "gradient_stored",
        Some(_) => "gradient_unknown",
        None => "gradient_malformed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Chunk;

    fn name(s: &str) -> Chunk<'static> {
        let mut bytes = s.as_bytes().to_vec();
        bytes.resize(40, 0);
        Chunk::data(*b"tdmn", bytes)
    }

    fn end() -> Chunk<'static> {
        name("ADBE Group End")
    }

    fn status(children: Vec<Chunk<'static>>) -> Option<&'static str> {
        let chunk = Chunk::list(*b"tdgp", children);
        PropGroup::from_chunk(&chunk).map(gradient_status)
    }

    #[test]
    fn omitted_record_requires_a_closed_group() {
        let start = name("ADBE Vector Grad Start Pt");
        let point = Chunk::list(*b"tdbs", vec![]);
        assert_eq!(status(vec![start, point, end()]), Some("gradient_default"));
        assert_eq!(status(vec![]), Some("gradient_malformed"));
        assert_eq!(status(vec![name(COLORS), end()]), Some("gradient_malformed"));
        assert_eq!(status(vec![end(), name(COLORS)]), Some("gradient_malformed"));
    }

    #[test]
    fn damaged_match_names_cannot_hide_a_color_record() {
        let truncated = Chunk::data(*b"tdmn", b"ADBE Vector Grad Colo".to_vec());
        let damaged = name("ADBE Vector Grad Colo\0s");
        for bad in [truncated, damaged] {
            assert_eq!(status(vec![bad, Chunk::list(*b"GCst", vec![]), end()]), Some("gradient_malformed"));
        }
        let data = || Chunk::data(*b"tdsb", vec![0; 4]);
        assert_eq!(status(vec![data(), end()]), Some("gradient_default"));
        assert_eq!(status(vec![end(), data()]), Some("gradient_malformed"));
        assert_eq!(status(vec![name(COLORS), data(), Chunk::list(*b"GCst", vec![]), end()]), Some("gradient_malformed"));
    }

    #[test]
    fn unverified_records_never_become_defaults() {
        let record = || Chunk::list(*b"GCst", vec![]);
        let keyed = Chunk::list(*b"tdbs", vec![Chunk::list(*b"list", vec![])]);
        assert_eq!(status(vec![name(COLORS), keyed, end()]), Some("gradient_driven"));
        assert_eq!(status(vec![name(COLORS), record(), end()]), Some("gradient_stored"));
        assert_eq!(status(vec![name(COLORS), Chunk::list(*b"????", vec![]), end()]), Some("gradient_unknown"));
        assert_eq!(status(vec![name(COLORS), record(), name(COLORS), record(), end()]), Some("gradient_duplicate"));
    }
}
