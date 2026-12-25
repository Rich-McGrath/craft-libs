//! Lexical expansion of unique, unconditional layer and composition aliases.
//! Only literal selectors accepted by the typed controller resolver qualify.
//! No dynamic lookup or script evaluation.
use super::{Pick, argument};

fn selector(s: &str, composition: bool) -> Option<(&str, &str)> {
    let s = s.trim_ascii_start();
    let (pick, tail) = argument(s)?;
    if composition && !matches!(pick, Pick::Name(_)) {
        return None;
    }
    Some((s[..s.len() - tail.len()].trim_ascii_end(), tail))
}

fn owner(src: &str) -> Option<String> {
    let src = src.trim_ascii();
    if src == "thisLayer" {
        return Some(src.into());
    }
    let (mut prefix, tail) = if let Some(rest) = src.strip_prefix("thisComp") {
        ("thisComp".to_owned(), rest)
    } else {
        let (call, tail) = selector(src.strip_prefix("comp")?, true)?;
        (format!("comp{call}"), tail)
    };
    if !tail.is_empty() {
        let rest = tail.trim_ascii_start().strip_prefix('.')?.trim_ascii_start().strip_prefix("layer")?;
        let (call, tail) = selector(rest, false)?;
        if !tail.is_empty() {
            return None;
        }
        prefix.push_str(".layer");
        prefix.push_str(call);
    }
    Some(prefix)
}

fn ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$')
}
fn declaration(src: &str) -> Option<(&str, String)> {
    let (lhs, rhs) = src.trim_ascii().split_once('=')?;
    let lhs = lhs.trim_ascii();
    let id = ["var", "let", "const"].iter().find_map(|kw| lhs.strip_prefix(kw).filter(|v| v.starts_with([' ', '\t']))).unwrap_or(lhs).trim_ascii();
    if id.len() > 64
        || id.is_empty()
        || id.as_bytes()[0].is_ascii_digit()
        || !id.bytes().all(ident)
        || matches!(
            id,
            "thisLayer"
                | "thisComp"
                | "thisProperty"
                | "comp"
                | "effect"
                | "parent"
                | "time"
                | "value"
                | "marker"
                | "key"
                | "Math"
                | "if"
                | "else"
                | "function"
                | "return"
                | "var"
                | "const"
                | "let"
        )
    {
        return None;
    }
    Some((id, owner(rhs)?))
}

fn protected(s: &str) -> Option<usize> {
    if s.starts_with("//") {
        return Some(s.find(['\n', '\r']).unwrap_or(s.len()));
    }
    if let Some(rest) = s.strip_prefix("/*") {
        return Some(rest.find("*/")? + 4);
    }
    let q = s.as_bytes()[0];
    if !matches!(q, b'\'' | b'"' | b'`') {
        return Some(0);
    }
    let mut escaped = false;
    for (i, c) in s.bytes().enumerate().skip(1) {
        if c == q && !escaped {
            return Some(i + 1);
        }
        escaped = !escaped && c == b'\\';
    }
    None
}

fn finish(out: &mut String, start: usize, aliases: &mut Vec<(String, String)>) -> Option<bool> {
    let Some((id, path)) = declaration(&out[start..]) else { return Some(false) };
    if aliases.len() >= 8 || out[..start].split(|c: char| !c.is_ascii() || !ident(c as u8)).any(|word| word == id) {
        return None;
    }
    aliases.push((id.to_owned(), path));
    out.truncate(start);
    Some(true)
}

pub(super) fn expand(mut src: &str) -> Option<String> {
    if src.len() > 4096 {
        return None;
    }
    let mut out = String::new();
    let mut aliases = Vec::<(String, String)>::new();
    let mut start = 0;
    let mut depth = 0usize;
    while !src.is_empty() {
        let size = protected(src)?;
        if size > 0 {
            out.push_str(&src[..size]);
            src = &src[size..];
            continue;
        }
        let n = src.bytes().take_while(|b| ident(*b)).count();
        if n > 0 {
            let (word, tail) = src.split_at(n);
            src = tail;
            if !out.trim_ascii_end().ends_with('.')
                && let Some((_, replacement)) = aliases.iter().find(|(id, _)| id == word)
            {
                let next = tail.trim_ascii_start().strip_prefix('.')?.trim_ascii_start();
                out.push_str(replacement);
                out.push('.');
                src = next;
            } else {
                out.push_str(word);
            }
        } else {
            let c = src.chars().next()?;
            src = &src[c.len_utf8()..];
            match c {
                '(' | '[' | '{' => depth = depth.checked_add(1)?,
                ')' | ']' | '}' => depth = depth.checked_sub(1)?,
                ';' | '\n' | '\r' if depth == 0 => {
                    if !finish(&mut out, start, &mut aliases)? {
                        out.push(c);
                    }
                    start = out.len();
                    continue;
                }
                _ => {}
            }
            out.push(c);
        }
        if out.len() > 4096 || depth > 32 {
            return None;
        }
    }
    (out.len() <= 4096 && depth == 0 && !out.trim_ascii().is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aliases_keep_selector_identity_and_do_not_change_quoted_names() {
        let s = "var ctrl = thisComp.layer('Title'); ctrl.effect('ctrl')(1) > 0 ? 100 : 0";
        assert_eq!(expand(s).as_deref(), Some(" thisComp.layer('Title').effect('ctrl')(1) > 0 ? 100 : 0"));
        let s = "var c=comp('Controls');\nL=c.layer(2)\nif (L.effect('a')(1)) { L.position; }";
        assert_eq!(expand(s).as_deref(), Some("\nif (comp('Controls').layer(2).effect('a')(1)) { comp('Controls').layer(2).position; }"));
        assert_eq!(expand("L=thisLayer;L.marker.key(1).time").as_deref(), Some("thisLayer.marker.key(1).time"));
        assert_eq!(expand("C=thisComp;C.layer(1).effect('C.layer')(2)").as_deref(), Some("thisComp.layer(1).effect('C.layer')(2)"));
        assert_eq!(expand("L=thisLayer; other.L + LONG + L.time").as_deref(), Some(" other.L + LONG + thisLayer.time"));
        assert_eq!(expand("x=1;L=thisLayer;L.position").as_deref(), Some("x=1;thisLayer.position"));
    }
    #[test]
    fn ambiguity_and_reassignments_cannot_select_a_layer() {
        for s in [
            "L=thisLayer;L=thisComp.layer(1);L.position",
            "L=thisLayer; if(time){L=0;}L.position",
            "L=thisLayer;L[0]",
            "L=1;L=thisLayer;L.time",
            "a=thisLayer;const a=3; a.time",
        ] {
            assert!(expand(s).is_none(), "{s}");
        }
        for s in [
            "L=thisComp.layer(name);L.position",
            "L=comp(2).layer(3);L.time",
            "if(time){L=thisLayer;} L.time",
            "L=thisComp.layer(0);L.time",
            "'L=thisLayer;L.time'",
        ] {
            assert_eq!(expand(s).as_deref(), Some(s));
        }
    }
}
