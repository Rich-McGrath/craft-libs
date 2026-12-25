//! Mutate the pinned original in memory only. Preserve all authored scale keys.
use craft_aep::{Body, Chunk};
use craft_mogrt::{
    Options, Project,
    composition::{decode, text_projection_summary, text_tracks},
    read,
};

fn property(children: &mut [Chunk<'static>], expr: &[u8]) -> bool {
    for i in 0..children.len() {
        if children[i].is(b"tdmn") && children[i].bytes().is_some_and(|b| b.split(|v| *v == 0).next() == Some(b"ADBE Scale")) {
            let Some(node) = children[i + 1..].iter_mut().find(|n| n.is_list(b"tdbs")) else { continue };
            let Body::List { children: items, .. } = &mut node.body else { continue };
            let h = items.iter_mut().find(|n| n.is(b"tdb4")).unwrap();
            let Body::Data(data) = &mut h.body else { panic!("header") };
            data.to_mut()[120] = 1;
            items.push(Chunk::data(*b"Utf8", expr.to_vec()));
            return true;
        }
        if property(children[i].children_mut(), expr) {
            return true;
        }
    }
    false
}

fn repeat(c: &mut Chunk<'static>, expr: &[u8]) -> bool {
    let Body::List { children, .. } = &mut c.body else { return false };
    let Some(index) = children.iter().position(|n| n.child(b"ldta").and_then(|h| h.bytes()).is_some_and(|b| b[131] == 0)) else {
        return children.iter_mut().any(|n| repeat(n, expr));
    };
    let mut clone = children[index].clone();
    let h = clone.children_mut().iter_mut().find(|c| c.is(b"ldta")).unwrap();
    let Body::Data(body) = &mut h.body else { panic!("header") };
    let data = body.to_mut();
    data[0..4].copy_from_slice(&701_u32.to_be_bytes());
    data[20..24].copy_from_slice(&1_u32.to_be_bytes());
    data[24..28].copy_from_slice(&1_u32.to_be_bytes());
    data[28..32].copy_from_slice(&4_u32.to_be_bytes());
    data[32..36].copy_from_slice(&1_u32.to_be_bytes());
    assert!(property(clone.children_mut(), expr));
    children.insert(index + 1, clone);
    true
}

#[test]
fn unsupported_parent_expression_preserves_authored_keys_and_distinct_visibility_only_in_partial_mode() {
    let Some(dir) = craft_testkit::corpus::pinned(Some("CRAFT_MOGRT_NATIVE"), include_str!("native.tsv")) else { return };
    let original = read(std::fs::read(dir.join("Export4/Native27.mogrt")).unwrap().into(), &Options::default()).unwrap();
    let baseline = text_tracks(&original).unwrap();
    for (expr, skip) in [("value", false), ("wiggle(2,5)", true), ("value;other()", true), ("bad\0record", true)] {
        let mut report = original.clone();
        let Some(Project::Aep { bytes, .. }) = &mut report.template.project else { panic!("original") };
        let mut file = craft_aep::parse(bytes).unwrap().into_owned();
        assert!(file.chunks.iter_mut().any(|c| repeat(c, expr.as_bytes())));
        *bytes = craft_aep::write(&file).unwrap().into();
        assert!(decode(&report).is_err());
        if expr.contains('\0') {
            assert!(text_tracks(&report).is_none());
            continue;
        }
        let tracks = text_tracks(&report).unwrap();
        assert_eq!(tracks.layers.len(), 2);
        let (first, second) = (&tracks.layers[0], &tracks.layers[1]);
        assert_eq!(first.visible_time_range(), None);
        assert_eq!(second.visible_time_range(), Some((30720, 122880)));
        assert_eq!(second.keys, baseline.layers[0].keys);
        assert_eq!(second.positions, baseline.layers[0].positions);
        assert!(!first.omitted_parent_expression());
        assert_eq!(second.omitted_parent_expression(), skip);
        if skip {
            assert_eq!(text_projection_summary(&report).values().next(), Some(&"projected_without_parent_expression"));
        }
    }
}
