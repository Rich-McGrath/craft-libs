//! Mutate the pinned original in memory only. Exercise projected transforms.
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
            // Discard the malformed copy. Its untouched sibling remains usable.
            let surviving = text_tracks(&report).unwrap();
            assert_eq!(surviving.layers.len(), 1);
            assert_eq!(surviving.layers[0].visible_time_range(), None);
            assert_eq!(text_projection_summary(&report).values().next(), Some(&"partial_instances"));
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
            assert!(second.omitted_channels().contains(&"scale"));
            if expr == "wiggle(2,5)" {
                assert!(second.omitted_channels().contains(&"scale_noise"));
                assert!(!second.omitted_channels().contains(&"timing_noise"));
            }
            assert_eq!(text_projection_summary(&report).values().next(), Some(&"projected_without_parent_expression"));
        }
    }
}

#[test]
fn scale_expression_overrides_keyed_parent_at_composition_times() {
    let Some(dir) = craft_testkit::corpus::pinned(Some("CRAFT_MOGRT_NATIVE"), include_str!("native.tsv")) else { return };
    let mut report = read(std::fs::read(dir.join("Export4/Native27.mogrt")).unwrap().into(), &Options::default()).unwrap();
    let Some(Project::Aep { bytes, .. }) = &mut report.template.project else { panic!("original") };
    let mut f = craft_aep::parse(bytes).unwrap().into_owned();
    assert!(f.chunks.iter_mut().any(|c| repeat(c, b"linear(time,1,3,[100,100],[25,25])")));
    *bytes = craft_aep::write(&f).unwrap().into();
    assert!(decode(&report).is_err());
    let tracks = text_tracks(&report).unwrap();
    let [untouched, edited] = tracks.layers.as_slice() else { panic!() };
    assert!(!edited.omitted_parent_expression());
    assert_ne!(untouched.keys, edited.keys);
    assert_eq!(edited.keys, [(30720, 100.), (92160, 25.)]);
    assert_eq!(edited.visible_time_range(), Some((30720, 122880)));
}

fn header<'a>(c: &'a mut Chunk<'static>) -> &'a mut [u8] {
    let n = c.children_mut().iter_mut().find(|n| n.is(b"ldta")).unwrap();
    let Body::Data(data) = &mut n.body else { panic!() };
    data.to_mut()
}

fn amend(c: &mut Chunk<'static>, source: &Chunk<'static>, case: &str) -> bool {
    let Body::List { children, .. } = &mut c.body else { return false };
    let Some(i) = children.iter().position(|n| n.child(b"ldta").and_then(|h| h.bytes()).is_some_and(|b| b[131] == 0)) else {
        return children.iter_mut().any(|n| amend(n, source, case));
    };
    let child = header(&mut children[i]);
    if let Some(delay) = match case {
        "early" => Some(-1_i32),
        "late" => Some(1),
        _ => None,
    } {
        child[12..16].copy_from_slice(&delay.to_be_bytes());
        child[16..20].copy_from_slice(&1_u32.to_be_bytes());
        return true;
    }
    child[132..136].copy_from_slice(&701_u32.to_be_bytes());
    if case == "parent_missing" {
        return true;
    }
    let mut null = source.clone();
    let h = header(&mut null);
    h[0..4].copy_from_slice(&701_u32.to_be_bytes());
    h[128..132].copy_from_slice(&0_u32.to_be_bytes());
    h[40..44].copy_from_slice(&child[40..44]);
    h[38] |= 0x80;
    h[39] &= !1;
    match case {
        "parent_3d" => h[38] |= 4,
        "oriented" => h[38] |= 0x40,
        "parent_cycle" => h[132..136].copy_from_slice(&child[0..4]),
        _ => {}
    }
    children.insert(i + 1, null);
    true
}

#[test]
fn project_spatial_parenting_and_signed_layer_starts() {
    let Some(dir) = craft_testkit::corpus::pinned(Some("CRAFT_MOGRT_NATIVE"), include_str!("native.tsv")) else { return };
    let original = read(std::fs::read(dir.join("Export4/Native27.mogrt")).unwrap().into(), &Options::default()).unwrap();
    for case in ["parent_missing", "parent_cycle", "parent_3d", "null", "oriented", "early", "late"] {
        let mut r = original.clone();
        let Some(Project::Aep { bytes, .. }) = &mut r.template.project else { panic!() };
        let mut f = craft_aep::parse(bytes).unwrap().into_owned();
        let source = f.walk().find(|(_, n)| n.child(b"ldta").and_then(|x| x.bytes()).is_some_and(|b| b[131] == 3)).unwrap().1.clone();
        assert!(f.chunks.iter_mut().any(|c| amend(c, &source, case)));
        *bytes = craft_aep::write(&f).unwrap().into();
        assert!(decode(&r).is_err());
        let summary = text_projection_summary(&r);
        if case.starts_with("parent_") {
            assert_eq!(summary.values().next(), Some(&case));
            assert!(text_tracks(&r).is_none());
            continue;
        }
        let tracks = text_tracks(&r).unwrap_or_else(|| panic!("{case} {summary:?}"));
        let l = &tracks.layers[0];
        match case {
            "oriented" => {
                assert!(l.omitted_channels().contains(&"orientation"));
                assert_eq!(l.positions, [(0, [1240., 540.]), (152576, [1170., 540.])]);
            }
            "null" => assert_eq!(l.positions, [(0, [1240., 540.]), (152576, [1170., 540.])]),
            "late" => {
                assert_eq!(l.visible_time_range(), Some((30720, 153600)));
                assert_eq!(l.keys[0], (30720, 100.));
            }
            "early" => {
                assert_eq!(l.visible_time_range(), Some((0, 122880)));
                assert_eq!(l.keys[0].0, 0);
                assert!((l.keys[0].1 - (100. - 1500. / 149.)).abs() < 1e-8);
            }
            _ => panic!(),
        }
    }
}

#[test]
fn signed_horizontal_scale_keys_project_independently() {
    let Some(dir) = craft_testkit::corpus::pinned(Some("CRAFT_MOGRT_NATIVE"), include_str!("native.tsv")) else { return };
    let mut report = read(std::fs::read(dir.join("Export4/Native27.mogrt")).unwrap().into(), &Options::default()).unwrap();
    let Some(Project::Aep { bytes, .. }) = &mut report.template.project else { panic!() };
    // Original 50% scale endpoint. Change its horizontal component only.
    let needle = [0.5f64.to_be_bytes(), 0.5f64.to_be_bytes(), 1f64.to_be_bytes()].concat();
    let offsets: Vec<_> = bytes.windows(needle.len()).enumerate().filter_map(|(i, b)| (b == needle).then_some(i)).collect();
    assert_eq!(offsets.len(), 1, "{offsets:?}");
    let i = offsets[0];
    std::sync::Arc::make_mut(bytes)[i..i + 8].copy_from_slice(&(-0.75_f64).to_be_bytes());
    assert!(decode(&report).is_err());
    let tracks = text_tracks(&report).unwrap();
    let l = &tracks.layers[0];
    assert!(l.horizontal_keys().contains(&(152576, -75.)));
    assert!(l.keys.contains(&(152576, 50.)));
    assert!(l.positions.contains(&(152576, [855., 540.])));
}

fn add_auxiliary(c: &mut Chunk<'static>, property: &Chunk<'static>, kind: u8, matte: bool) -> bool {
    if c.child(b"ldta").and_then(|n| n.bytes()).is_some_and(|v| v[131] == kind) {
        if matte {
            header(c)[107] = 1;
        } else if let Body::List { children, .. } = &mut c.body {
            children.push(property.clone());
        }
        return true;
    }
    c.children_mut().iter_mut().any(|n| add_auxiliary(n, property, kind, matte))
}

#[test]
fn extra_animation_or_missing_matte_preserves_transform_keys_only_in_partial_projection() {
    let Some(dir) = craft_testkit::corpus::pinned(Some("CRAFT_MOGRT_NATIVE"), include_str!("native.tsv")) else { return };
    let original = read(std::fs::read(dir.join("Export4/Native27.mogrt")).unwrap().into(), &Options::default()).unwrap();
    let baseline = text_tracks(&original).unwrap();
    for (kind, matte) in [(0, false), (3, false), (0, true)] {
        let mut report = original.clone();
        let Some(Project::Aep { bytes, .. }) = &mut report.template.project else { panic!() };
        let mut f = craft_aep::parse(bytes).unwrap().into_owned();
        let animated = f.walk().find(|(_, n)| n.is_list(b"tdbs") && n.descendants().any(|(_, c)| c.is(b"ldat"))).unwrap().1.clone();
        assert!(f.chunks.iter_mut().any(|c| add_auxiliary(c, &animated, kind, matte)));
        *bytes = craft_aep::write(&f).unwrap().into();
        assert!(decode(&report).is_err());
        let tracks = text_tracks(&report).unwrap_or_else(|| panic!("{:?}", text_projection_summary(&report)));
        let l = &tracks.layers[0];
        assert_eq!(l.omitted_animation(), !matte);
        assert_eq!(l.omitted_matte(), matte);
        assert_eq!(l.keys, baseline.layers[0].keys);
        assert_eq!(l.positions, baseline.layers[0].positions);
    }
}
