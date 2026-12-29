//! Local corpus only. Do not include these binary packages in git.
#![cfg(not(target_arch = "wasm32"))]
use craft_mogrt::{IssueCode, Kind, Options, Project, Ratio, ReadError, Role, Value, read};
use craft_testkit::{
    corpus,
    hostile::{HammerConfig, hammer},
};
use craft_zip::{Archive, Compression, Limits, Writer};
use std::sync::Arc;

#[cfg(feature = "legacy-composition")]
mod native;
#[cfg(feature = "legacy-composition")]
mod parent42;

fn fixture(name: &str) -> Option<Arc<[u8]>> {
    let dir = corpus::pinned(Some("CRAFT_MOGRT"), include_str!("local.tsv"))?;
    Some(std::fs::read(dir.join(name)).expect("verified package").into())
}

#[test]
fn author_order_and_typed_defaults_survive_reverse_group_references() {
    let Some(input) = fixture("01-lower-third.mogrt") else { return };
    let report = read(input.clone(), &Options::default()).unwrap();
    let t = &report.template;
    assert!(Arc::ptr_eq(&input, &t.package));
    assert_eq!(t.kind, Kind::AfterEffects);
    assert!(matches!(&t.project,Some(Project::Aep{composition_hint:Some(name),..}) if name==&t.name));
    let frame = t.frame.as_ref().unwrap();
    assert_eq!((frame.width, frame.height), (1920, 1080));
    assert_eq!(frame.fps, Some(Ratio { numerator: 30, denominator: 1 }));
    assert_eq!(t.duration, Some(Ratio { numerator: 5, denominator: 1 }));
    assert!(t.thumbnail_png.is_some() && t.preview_mp4.is_some());
    let [identity, name, shadow, colour, opacity, only] = t.items.as_slice() else { panic!("T1 panel layout") };
    assert_eq!(name.group_id.as_ref(), Some(&identity.id));
    assert_eq!(identity.label, "Identity");
    assert_eq!(shadow.label, "Shadow");
    for item in [colour, opacity, only] {
        assert_eq!(item.group_id.as_ref(), Some(&shadow.id));
    }
    assert!(matches!(&name.role,Role::Editable{default:Value::Text(s),..} if s=="Mira Vale"));
    assert!(matches!(&colour.role,Role::Editable{default:Value::Rgba(v),..} if v.map(|c|(c*255.).round() as u8)==[0,191,200,255]));
    assert!(matches!(opacity.role, Role::Editable { default: Value::Slider { value: 50., min: Some(0.), max: Some(100.) }, .. }));
    assert!(matches!(only.role, Role::Editable { default: Value::Checkbox(false), .. }));
    assert!(report.issues.iter().any(|i| i.code == IssueCode::OrderUnverified));
    assert!(report.issues.iter().any(|i| i.code == IssueCode::FlagConflict));
    assert_eq!(t.effects, ["ADBE Drop Shadow"]);
}

#[test]
fn premiere_layer_metadata_is_hidden_while_text_keeps_its_spaces() {
    let Some(input) = fixture("02-native-graphic.mogrt") else { return };
    let r = read(input, &Options::default()).unwrap();
    let t = r.template;
    assert_eq!(t.kind, Kind::Premiere);
    assert!(matches!(t.project,Some(Project::Prproj{bytes}) if bytes.starts_with(b"\x1f\x8b")));
    let [shape, text] = t.items.as_slice() else { panic!("T2 panel layout") };
    assert!(shape.hidden && matches!(shape.role, Role::NativeLayerName(_)));
    assert!(matches!(&text.role,Role::Editable{default:Value::Text(s),font:None} if s=="Field Notes  /  02"));
    assert!(!r.partial, "{:?}", r.issues);
}

#[test]
fn font_reference_matches_control_style() {
    let Some(input) = fixture("03-font-test.mogrt") else { return };
    let r = read(input, &Options::default()).unwrap();
    let t = r.template;
    assert_eq!(t.fonts, ["SourceCodePro-Bold"]);
    assert!(t.embedded_fonts.is_empty());
    assert!(r.issues.iter().any(|i| i.code == IssueCode::ExternalFont));
    assert!(matches!(&t.items[0].role,Role::Editable{default:Value::Text(s),font:Some(style)}
        if s=="Orbit 03" && style.face.as_ref()==t.fonts.first() && style.size_px==Some(128.)));
}

#[test]
fn comment_does_not_become_an_editable_string() {
    let Some(input) = fixture("04-no-controls.mogrt") else { return };
    let t = read(input, &Options::default()).unwrap().template;
    assert_eq!(t.items.len(), 1);
    assert_eq!(t.items[0].role, Role::Comment("Fixed scale animation".into()));
    assert!(t.fonts.is_empty());
}

fn definition(seed: &[u8]) -> Vec<u8> {
    Archive::open(seed, Limits { max_entries: 8, max_total_bytes: 1 << 20 }).unwrap().read("definition.json", 1 << 20).unwrap().unwrap()
}

fn repack(data: &[u8]) -> Arc<[u8]> {
    let mut writer = Writer::new();
    writer.add("definition.json", data, Compression::Stored).unwrap();
    writer.finish().unwrap().into()
}

// Reader-authored packages, built in memory with the existing OFL fixture
// documented in ATTRIBUTION.md. T3 itself remains a reference-only export.
const INTER: &[u8] = include_bytes!("../../../ui-contract/fonts/inter/Inter-Regular.ttf");

fn font_package(outer: &[(&str, &[u8])], nested: &[(&str, &[u8])]) -> Arc<[u8]> {
    let mut zip = Writer::new();
    let definition = serde_json::json!({
        "capsuleID":"test", "capsuleName":"Font case", "authorApp":"aefx",
        "clientControls":[], "apiVersion":"2.3", "sourceInfoLocalized":{"en_US":{}},
        "usedFontsLocalized":{"en_US":["Inter-Regular"]}, "usedEffects":[]
    });
    zip.add("definition.json", &serde_json::to_vec(&definition).unwrap(), Compression::Stored).unwrap();
    for &(name, data) in outer {
        zip.add(name, data, Compression::Stored).unwrap();
    }
    if !nested.is_empty() {
        let mut wrapper = Writer::new();
        for &(name, data) in nested {
            wrapper.add(name, data, Compression::Stored).unwrap();
        }
        zip.add("project.aegraphic", &wrapper.finish().unwrap(), Compression::Stored).unwrap();
    }
    zip.finish().unwrap().into()
}

#[test]
fn plain_faces_match_references_by_internal_name_across_both_zip_layers() {
    let member = [("resources/unrelated.TTF", INTER)];
    for package in [font_package(&member, &[]), font_package(&[], &member)] {
        let report = read(package, &Options::default()).unwrap();
        let [font] = report.template.embedded_fonts.as_slice() else { panic!("expected one eligible face") };
        assert_eq!(font.bytes.as_ref(), INTER);
        assert_eq!(font.postscript_name, report.template.fonts[0]);
        assert_eq!(font.family, "Inter");
        assert_eq!(font.fs_type, 0);
        assert!(!report.issues.iter().any(|i| i.code == IssueCode::ExternalFont));
    }
}

#[test]
fn duplicate_face_names_never_bind_and_share_one_font_budget() {
    let package = font_package(&[("one.ttf", INTER)], &[("two.ttf", INTER)]);
    let report = read(package.clone(), &Options::default()).unwrap();
    assert!(report.template.embedded_fonts.is_empty());
    for code in [IssueCode::AmbiguousFont, IssueCode::ExternalFont] {
        assert!(report.issues.iter().any(|i| i.code == code));
    }
    let mut options = Options::default();
    options.limits.font_entries = 1;
    assert!(matches!(read(package.clone(), &options), Err(ReadError::LimitExceeded)));
    options.limits.font_entries = 2;
    options.limits.font_bytes = INTER.len() as u64 * 2 - 1;
    assert!(matches!(read(package, &options), Err(ReadError::LimitExceeded)));
}

#[test]
fn damaged_or_wrapped_fonts_are_left_opaque() {
    let package = font_package(&[("font.odttf", INTER), ("fake.otf", b"OTTO"), ("bad.ttf", &INTER[..INTER.len() / 2])], &[]);
    let report = read(package, &Options::default()).unwrap();
    assert!(report.template.embedded_fonts.is_empty());
    assert_eq!(report.issues.iter().filter(|i| i.code == IssueCode::UnsupportedFont).count(), 3);
    assert!(report.issues.iter().any(|i| i.code == IssueCode::ExternalFont));
}

#[test]
fn missing_previews_and_unknown_controls_remain_partial_when_diagnostics_are_capped() {
    let Some(seed) = fixture("04-no-controls.mogrt") else { return };
    let mut json: serde_json::Value = serde_json::from_slice(&definition(&seed)).unwrap();
    json["clientControls"][0]["type"] = 999.into();
    let mut options = Options::default();
    options.limits.diagnostics = 0;
    let r = read(repack(&serde_json::to_vec(&json).unwrap()), &options).unwrap();
    assert!(r.partial && r.issues.is_empty() && r.omitted > 0);
    assert_eq!(r.template.items[0].role, Role::Unknown);
    assert!(r.template.project.is_none());
}

#[test]
fn duplicate_keys_and_identity_are_fatal() {
    let Some(seed) = fixture("04-no-controls.mogrt") else { return };
    let mut bytes = definition(&seed);
    let start = bytes.iter().position(|b| *b == b'{').unwrap() + 1;
    bytes.splice(start..start, br#""capsuleID":"duplicate","#.iter().copied());
    assert!(matches!(read(repack(&bytes), &Options::default()), Err(ReadError::InvalidDefinition)));
    let mut json: serde_json::Value = serde_json::from_slice(&definition(&seed)).unwrap();
    let items = json["clientControls"].as_array_mut().unwrap();
    items.push(items[0].clone());
    assert!(matches!(read(repack(&serde_json::to_vec(&json).unwrap()), &Options::default()), Err(ReadError::AmbiguousIdentity)));
}

#[test]
fn nested_entries_spend_the_outer_budget() {
    let Some(input) = fixture("03-font-test.mogrt") else { return };
    let mut options = Options::default();
    options.limits.entries = 5;
    assert!(matches!(read(input.clone(), &options), Err(ReadError::LimitExceeded)));
    options.limits.entries = 6;
    assert!(read(input, &options).is_ok());
}

// Every truncation plus bounded mutations. Use T3, the smallest package.
#[test]
fn corrupt_packages_do_not_panic() {
    let Some(input) = fixture("03-font-test.mogrt") else { return };
    hammer(&HammerConfig::new("T3", 32), &input, |bytes| {
        let _ = read(bytes.into(), &Options::default());
    });
}

#[test]
fn corrupt_unknown_member_is_fatal_even_when_definition_is_valid() {
    let Some(seed) = fixture("03-font-test.mogrt") else { return };
    let data = definition(&seed);
    let mut writer = Writer::new();
    writer.add("definition.json", &data, Compression::Stored).unwrap();
    writer.add("extra", &data, Compression::Stored).unwrap();
    let mut archive = writer.finish().unwrap();
    let pos = archive.windows(data.len()).rposition(|b| b == data).unwrap();
    archive[pos] ^= 1;
    assert!(matches!(read(archive.into(), &Options::default()), Err(ReadError::IntegrityFailure)));
}

#[test]
fn conflicting_parents_never_choose_by_iteration_order() {
    let Some(seed) = fixture("01-lower-third.mogrt") else { return };
    let mut json: serde_json::Value = serde_json::from_slice(&definition(&seed)).unwrap();
    let name_id = json["clientControls"][1]["id"].clone();
    json["clientControls"][2]["value"].as_array_mut().unwrap().push(name_id);
    let r = read(repack(&serde_json::to_vec(&json).unwrap()), &Options::default()).unwrap();
    assert!(r.issues.iter().any(|i| i.code == IssueCode::GroupConflict));
    assert!(r.template.items[1].group_id.is_none());
}

#[test]
fn ambiguous_member_case_and_deep_json_are_rejected() {
    let Some(seed) = fixture("04-no-controls.mogrt") else { return };
    let data = definition(&seed);
    let mut writer = Writer::new();
    writer.add("definition.json", &data, Compression::Stored).unwrap();
    writer.add("Definition.json", &data, Compression::Stored).unwrap();
    assert!(matches!(read(writer.finish().unwrap().into(), &Options::default()), Err(ReadError::DuplicateMember)));
    let mut json: serde_json::Value = serde_json::from_slice(&data).unwrap();
    let mut deep = serde_json::Value::Null;
    for _ in 0..65 {
        deep = serde_json::Value::Array(vec![deep]);
    }
    json["extra"] = deep;
    assert!(matches!(read(repack(&serde_json::to_vec(&json).unwrap()), &Options::default()), Err(ReadError::LimitExceeded)));
}

#[cfg(feature = "legacy-composition")]
#[test]
fn composition_targets_do_not_depend_on_labels_or_original_ids() {
    use craft_mogrt::composition::{Channel, Content, Unsupported, decode};
    for (name, n) in [("01-lower-third.mogrt", 4), ("03-font-test.mogrt", 1), ("04-no-controls.mogrt", 0)] {
        let Some(input) = fixture(name) else { return };
        let mut r = read(input, &Options::default()).unwrap();
        let c = decode(&r).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(c.controls.len(), n);
        assert_eq!(c.layers.len(), 1);
        let l = &c.layers[0];
        assert!(c.controls.values().all(|t| t.layer == l.id));
        if n == 0 {
            assert!(matches!(l.content, Content::Rectangle { .. }));
            assert_eq!(l.keys.len(), 2);
            assert_eq!(l.keys[0], (0, 100.));
            assert_eq!(l.keys[1].1, 8.);
            assert_eq!(i64::from(l.keys[1].0) * 30, 149 * i64::from(c.timescale));
            continue;
        }
        if n == 4 {
            let Content::Text { shadow: Some(s), .. } = &l.content else { panic!("missing shadow") };
            assert_eq!(s.distance, 5.);
            assert_eq!(s.opacity, 50.);
            assert_eq!(c.controls[&r.template.items[3].id].channel, Channel::Color);
        }
        let text = r.template.items.iter_mut().find(|i| matches!(i.role, Role::Editable { default: Value::Text(_), .. })).unwrap();
        let orig = text.id.clone();
        text.id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into();
        text.label = "Changed".into();
        let new = text.id.clone();
        assert!(matches!(decode(&r), Err(Unsupported::Binding)));
        let Some(Project::Aep { bytes, .. }) = &mut r.template.project else { panic!() };
        let bytes = Arc::make_mut(bytes);
        while let Some(i) = bytes.windows(orig.len()).position(|b| b == orig.as_bytes()) {
            bytes[i..i + orig.len()].copy_from_slice(new.as_bytes())
        }
        assert_eq!(decode(&r).unwrap().controls[&new].channel, Channel::Text);
    }
}

#[cfg(feature = "legacy-composition")]
#[test]
fn disabled_shadow_does_not_claim_controls_on_a_recovered_title() {
    use craft_mogrt::composition::{Content, Reason, decode_detailed, text_tracks};
    let Some(bytes) = fixture("01-lower-third.mogrt") else { return };
    let mut r = read(bytes, &Options::default()).unwrap();
    let baseline = decode_detailed(&r).unwrap();
    let Some(Project::Aep { bytes, .. }) = &mut r.template.project else { panic!("expected project") };
    let flag = {
        let file = craft_aep::parse(bytes).unwrap();
        let p = craft_aep::Project::new(&file).unwrap();
        let c = p.all_items().into_iter().find_map(|i| i.comp()).unwrap();
        let header = c.layers().next().unwrap().chunk().child(b"ldta").unwrap().bytes().unwrap();
        header.as_ptr() as usize - bytes.as_ptr() as usize + 39
    };
    Arc::make_mut(bytes)[flag] &= !4;
    assert_eq!(decode_detailed(&r).unwrap_err().reason, Reason::Effect);
    let tracks = text_tracks(&r).unwrap();
    assert_eq!(tracks.layers[0].position, baseline.layers[0].position);
    assert_eq!(tracks.controls.len(), 1);
    assert!(matches!(tracks.layers[0].content, Content::Text { shadow: None, .. }));
}

#[cfg(feature = "legacy-composition")]
#[test]
fn earlier_panels_preserve_ids_without_group_rows() {
    use craft_mogrt::composition::{Reason, decode_detailed, panel_summary, text_tracks};
    let Some(bytes) = fixture("01-lower-third.mogrt") else { return };
    let mut r = read(bytes, &Options::default()).unwrap();
    let baseline = decode_detailed(&r).unwrap().controls;
    assert_eq!(panel_summary(&r), Some((1, 3)));
    assert_eq!(text_tracks(&r).unwrap().controls, baseline);
    for tag in [b"CIF3", b"CIF2", b"CIFO"] {
        let Some(Project::Aep { bytes, .. }) = &mut r.template.project else { panic!("expected AEP") };
        let bytes = Arc::make_mut(bytes);
        let pos = bytes.windows(4).position(|s| s == tag).unwrap();
        bytes[pos..pos + 4].copy_from_slice(b"none");
        if tag != b"CIFO" {
            assert_eq!(decode_detailed(&r).unwrap().controls, baseline);
            assert_eq!(panel_summary(&r), Some((1, 3)));
        }
    }
    assert_eq!(decode_detailed(&r).unwrap_err().reason, Reason::PanelMissing);
    assert_eq!(panel_summary(&r), None);
}

#[cfg(feature = "legacy-composition")]
#[test]
fn legacy_panel_without_text_rows_can_recover_style_but_not_a_track() {
    use craft_mogrt::composition::{panel_summary, text_styles, text_tracks};
    let Some(input) = fixture("03-font-test.mogrt") else { return };
    let mut report = read(input, &Options::default()).unwrap();
    let Some(Project::Aep { bytes, .. }) = &mut report.template.project else { panic!("expected AEP") };
    let bytes = Arc::make_mut(bytes);
    for tag in [b"CIF3", b"CIF2", b"CCtl"] {
        while let Some(pos) = bytes.windows(4).position(|s| s == tag) {
            bytes[pos..pos + 4].copy_from_slice(b"none");
        }
    }
    assert_eq!(panel_summary(&report), Some((0, 0)));
    assert!(text_tracks(&report).is_none());
    assert_eq!(text_styles(&report).len(), 1);
}

#[cfg(feature = "legacy-composition")]
#[test]
fn unrelated_panel_failures_do_not_remove_valid_text_or_resurrect_old_paths() {
    use craft_mogrt::composition::{Reason, decode_detailed, panel_summary, text_tracks};
    let Some(input) = fixture("01-lower-third.mogrt") else { return };
    let mut report = read(input, &Options::default()).unwrap();
    let id = report.template.items[3].id.clone();
    report.template.items[3].id.push('!');
    assert_eq!(decode_detailed(&report).unwrap_err().reason, Reason::PanelId);
    assert_eq!(panel_summary(&report), Some((1, 2)));
    let recovered = text_tracks(&report).unwrap();
    assert_eq!(recovered.controls.len(), 3);
    assert!(!recovered.controls.contains_key(&id));
    report.template.items[3].id = id;
    for (path, expected) in [("ADBE Drop Shadow-0001", (1, 2)), ("ADBE Text Document", (0, 2))] {
        let Some(Project::Aep { bytes, .. }) = &mut report.template.project else { panic!("expected AEP") };
        let range = {
            let file = craft_aep::parse(bytes).unwrap();
            let p = craft_aep::Project::new(&file).unwrap();
            let comp = p.all_items().into_iter().find(|i| i.comp().is_some()).unwrap();
            let panel = comp.chunk().child_list(b"CIF3").unwrap();
            let body = panel
                .children()
                .filter_map(|c| c.child_list(b"CPrp")?.child(b"Utf8")?.bytes())
                .find(|b| b.windows(path.len()).any(|w| w == path.as_bytes()))
                .unwrap();
            body.as_ptr() as usize - bytes.as_ptr() as usize + body.windows(path.len()).position(|w| w == path.as_bytes()).unwrap()
        };
        Arc::make_mut(bytes)[range] = b'X';
        assert_eq!(decode_detailed(&report).unwrap_err().reason, Reason::PanelPath);
        assert_eq!(panel_summary(&report), Some(expected));
        assert_eq!(text_tracks(&report).is_some(), expected.0 == 1);
    }
}

#[cfg(feature = "legacy-composition")]
#[test]
fn older_versions_still_require_valid_bindings() {
    let Some(seed) = fixture("03-font-test.mogrt") else { return };
    for version in ["1.0", "1.5.1", "2.2", "1.invalid", "2.4"] {
        let mut json: serde_json::Value = serde_json::from_slice(&definition(&seed)).unwrap();
        json["apiVersion"] = version.into();
        let r = read(repack(&serde_json::to_vec(&json).unwrap()), &Options::default()).unwrap();
        let issue = if matches!(version, "2.4" | "1.invalid") { IssueCode::UnknownVersion } else { IssueCode::LegacyVersion };
        assert!(r.issues.iter().any(|i| i.code == issue));
        assert!(craft_mogrt::composition::decode(&r).is_err());
    }
}

#[test]
fn xml_project_and_footage_stay_in_memory() {
    let xml = br#"<AfterEffectsProject><Fold><head bdata="00"/></Fold></AfterEffectsProject>"#;
    let package = font_package(&[], &[("test.AEPX", xml), ("assets/source.bin", &[11, 20])]);
    let ae = craft_mogrt::AeMogrtPackage::read(package, &Options::default()).unwrap();
    assert_eq!(ae.project_bytes.as_ref(), xml);
    assert_eq!(ae.footage, [("assets/source.bin".to_owned(), vec![11, 20])]);
    assert!(ae.bindings.is_empty());
    let duplicate = font_package(&[], &[("test.aepx", xml), ("other.aepx", xml)]);
    assert!(craft_mogrt::AeMogrtPackage::read(duplicate, &Options::default()).is_err());
}
