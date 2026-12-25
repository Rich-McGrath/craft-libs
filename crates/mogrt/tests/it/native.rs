use craft_mogrt::{
    Options, ReadReport,
    composition::{Channel, Content, decode},
    read,
};
use craft_testkit::corpus;

fn original(path: &str) -> Option<ReadReport> {
    let dir = corpus::pinned(Some("CRAFT_MOGRT_NATIVE"), include_str!("native.tsv"))?;
    let input = std::fs::read(dir.join(path)).expect("verified package");
    Some(read(input.into(), &Options::default()).expect("read original template"))
}

#[test]
fn child_text_and_fill_only_shape_follow_precomp_scale() {
    let Some(report) = original("Export4/Native27.mogrt") else { return };
    let c = decode(&report).unwrap();
    let [text, plate] = c.layers.as_slice() else { panic!("expected text above rectangle") };
    assert_eq!(c.controls.len(), 1);
    let target = c.controls.values().next().unwrap();
    assert_eq!((target.composition, target.layer, target.channel), (text.composition, text.id, Channel::Text));
    assert_eq!(text.composition, plate.composition);
    assert_ne!(text.id, plate.id);
    assert!(matches!(&text.content, Content::Text { value, size: 96., .. } if value == "Orbit"));
    let Content::Rectangle { size, fill, stroke, width } = plate.content else { panic!("expected rectangle") };
    assert_eq!(size, [480., 180.]);
    assert_eq!(fill, [0.1, 0.4, 0.8, 1.]);
    assert_eq!((stroke, width), ([0.; 4], 0.));
    assert_eq!(c.timescale, 30720);
    let end = 149 * 1024;
    assert_eq!(text.keys, [(0, 100.), (end, 50.)]);
    assert_eq!(plate.keys, text.keys);
    assert_eq!(text.positions, [(0, [1100., 540.]), (end, [1030., 540.])]);
    assert_eq!(plate.positions, [(0, [960., 540.]), (end, [960., 540.])]);
}

#[test]
fn only_the_enabled_decimal_overrides_its_stored_channel() {
    let Some(mut report) = original("Export5/Expression28.mogrt") else { return };
    let c = decode(&report).unwrap();
    let [text] = c.layers.as_slice() else { panic!("expected one text layer") };
    assert_eq!(c.controls.len(), 1);
    assert_eq!(c.controls.values().next().unwrap().channel, Channel::Text);
    assert!(matches!(&text.content, Content::Text { value, .. } if value == "Saffron"));
    assert_eq!(text.opacity, 62.5);
    assert_eq!(text.rotation, 0.);
    assert!(text.opacities.is_empty() && text.rotations.is_empty());

    let Some(craft_mogrt::Project::Aep { bytes, .. }) = &report.template.project else { panic!("missing project") };
    let offsets = bytes.windows(4).enumerate().filter_map(|(i, b)| (b == b"62.5").then_some(i)).collect::<Vec<_>>();
    let [offset] = offsets.as_slice() else { panic!("expected one opacity expression") };
    for replacement in [b"time", b"1+20", b"1;99", b"0123", b"-1.0", b"101.", b"1001", b"0x10"] {
        let Some(craft_mogrt::Project::Aep { bytes, .. }) = &mut report.template.project else { unreachable!() };
        std::sync::Arc::make_mut(bytes)[*offset..*offset + 4].copy_from_slice(replacement);
        assert!(matches!(decode(&report), Err(craft_mogrt::composition::Unsupported::Layer)));
        let failure = craft_mogrt::composition::decode_detailed(&report).unwrap_err();
        assert_eq!(failure.stage, craft_mogrt::composition::Unsupported::Layer);
        assert_eq!(failure.reason.code(), "expression");
    }
}

#[test]
fn detailed_failure_distinguishes_geometry_controls_and_source_bytes() {
    use craft_mogrt::composition::{Reason, decode_detailed};
    let Some(mut report) = original("Export4/Native27.mogrt") else { return };
    let check = |r: &ReadReport, reason| {
        let e = decode_detailed(r).unwrap_err();
        assert_eq!(e.stage, decode(r).unwrap_err());
        assert_eq!(e.reason, reason);
    };
    report.template.items[0].id.push('x');
    check(&report, Reason::Panel);
    report.template.duration.as_mut().unwrap().numerator += 1;
    check(&report, Reason::Duration);
    report.template.duration.as_mut().unwrap().numerator -= 1;
    report.template.frame.as_mut().unwrap().width += 1;
    check(&report, Reason::Geometry);
    report.template.project = None;
    check(&report, Reason::ProjectBytes);
    report.omitted = 1;
    check(&report, Reason::Diagnostics);
}

#[test]
fn partial_text_keeps_only_unambiguous_defaults_in_the_right_coordinate_space() {
    use craft_mogrt::composition::{text_styles, text_tracks};
    let Some(mut root) = original("Export5/Expression28.mogrt") else { return };
    let c = text_tracks(&root).expect("root text with a literal opacity");
    let id = c.controls.keys().next().unwrap();
    assert_eq!(c.layers[0].opacity, 62.5);
    assert!(text_styles(&root).contains_key(id));
    let bound = root.template.items.iter_mut().find(|i| i.id == *id).unwrap();
    let craft_mogrt::Role::Editable { default: craft_mogrt::Value::Text(text), .. } = &mut bound.role else { panic!("text") };
    *text = "Alternate default".into();
    assert!(text_styles(&root).contains_key(id));
    assert!(text_tracks(&root).unwrap().controls.contains_key(id));
    let mut duplicate = root.template.items.iter().find(|i| i.id == *id).unwrap().clone();
    duplicate.id.push_str("_ambiguous");
    root.template.items.push(duplicate);
    assert!(text_tracks(&root).is_none());
    assert!(text_styles(&root).is_empty());

    let Some(nested) = original("Export4/Native27.mogrt") else { return };
    let projected = text_tracks(&nested).unwrap();
    assert_eq!(projected.layers.len(), 1);
    assert!(!projected.layers[0].positions.is_empty());
    assert_eq!(projected.layers[0].positions, decode(&nested).unwrap().layers[0].positions);
    assert!(text_styles(&nested).values().any(|c| matches!(c, Content::Text { value, size:96.,.. } if value=="Orbit")));
}
