//! Plain OpenType resources only. No Adobe-specific location or encoding is inferred.
//! Structural validation uses craft-font-store. The OS/2 policy follows the
//! OpenType fsType fields used by craft-font-subset, with a stricter allowlist
//! for editable projects. A missing permission record is not an opt-in.

use crate::{Context, EmbeddedFont, IssueCode};
use skrifa::{FontRef, MetadataProvider, raw::TableProvider, string::StringId};
use std::collections::HashSet;

pub(super) fn candidate(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| matches!(ext.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc" | "otc" | "odttf" | "woff" | "woff2"))
}

#[derive(Default)]
pub(super) struct Faces {
    seen: HashSet<String>,
    pub accepted: Vec<EmbeddedFont>,
}

impl Faces {
    pub fn collect(&mut self, name: &str, bytes: Vec<u8>, field: &'static str, ctx: &mut Context) {
        let Some((postscript_name, family, fs_type)) = identify(name, &bytes) else {
            ctx.issue(IssueCode::UnsupportedFont, None, field);
            return;
        };
        if !self.seen.insert(postscript_name.to_ascii_lowercase()) {
            // An ambiguous name must never pick a winner by ZIP order.
            self.accepted.retain(|f| !f.postscript_name.eq_ignore_ascii_case(&postscript_name));
            ctx.issue(IssueCode::AmbiguousFont, None, field);
        } else if editable(fs_type) {
            self.accepted.push(EmbeddedFont { bytes: bytes.into(), postscript_name, family, fs_type });
        } else {
            ctx.issue(IssueCode::UnsupportedFont, None, "fsType");
        }
    }
}

fn editable(fs_type: u16) -> bool {
    // Installable or editable. Do not infer permission from combined, reserved,
    // restricted, preview-only, no-subsetting or bitmap-only bits.
    matches!(fs_type, 0 | 8)
}

fn identify(name: &str, bytes: &[u8]) -> Option<(String, String, u16)> {
    // Reject wrappers before preflight, which also supports web font decoding.
    let ext = name.rsplit_once('.')?.1;
    if !(ext.eq_ignore_ascii_case("ttf") || ext.eq_ignore_ascii_case("otf")) || !(bytes.starts_with(b"\0\x01\0\0") || bytes.starts_with(b"OTTO")) {
        return None;
    }
    craft_font_store::preflight_font(bytes).ok()?;
    let font = FontRef::new(bytes).ok()?;
    let fs_type = font.os2().ok()?.fs_type();
    if font.name().ok()?.count() > 1024 {
        return None;
    }
    let mut names = font.localized_strings(StringId::POSTSCRIPT_NAME).map(|s| s.chars().take(128).collect::<String>());
    let ps = names.next()?;
    if ps.is_empty() || ps.len() >= 128 || ps.bytes().any(|b| !b.is_ascii_graphic() || b"[](){}<>/%\\".contains(&b)) || names.any(|other| other != ps)
    {
        return None;
    }
    let family = [StringId::TYPOGRAPHIC_FAMILY_NAME, StringId::FAMILY_NAME]
        .into_iter()
        .find_map(|id| font.localized_strings(id).english_or_first())?
        .chars()
        .take(257)
        .collect::<String>();
    if family.trim().is_empty() || family.chars().count() > 256 || family.chars().any(char::is_control) {
        return None;
    }
    Some((ps, family, fs_type))
}

#[cfg(test)]
mod tests {
    #[test]
    fn editable_uses_a_closed_permission_set() {
        assert!(super::editable(0) && super::editable(8));
        for flags in [1, 2, 4, 6, 10, 12, 0x100, 0x200, 0x208, u16::MAX] {
            assert!(!super::editable(flags));
        }
    }
}
