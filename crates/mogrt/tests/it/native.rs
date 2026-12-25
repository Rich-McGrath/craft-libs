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

// Mutate only the in-memory original's root work area, using craft-aep's
// CompHeader offsets. No package or project is written back.
fn set_work_area(report: &mut ReadReport, start: u32, end: u32) {
    let Some(craft_mogrt::Project::Aep { bytes, composition_hint, .. }) = &mut report.template.project else { panic!("expected AEP") };
    let offset = {
        let file = craft_aep::parse(bytes).unwrap();
        let p = craft_aep::Project::new(&file).unwrap();
        let comp = p.all_items().into_iter().filter_map(|i| i.comp()).find(|c| c.name() == *composition_hint).unwrap();
        let cdta = comp.item().chunk().child(b"cdta").unwrap().bytes().unwrap();
        let mut matches = bytes.windows(cdta.len()).enumerate().filter(|(_, b)| *b == cdta);
        let (offset, _) = matches.next().unwrap();
        assert!(matches.next().is_none());
        offset
    };
    let bytes = std::sync::Arc::make_mut(bytes);
    bytes[offset + 28..offset + 32].copy_from_slice(&start.to_be_bytes());
    bytes[offset + 36..offset + 40].copy_from_slice(&end.to_be_bytes());
}

#[test]
fn shorter_zero_origin_work_area_keeps_original_key_times() {
    use craft_mogrt::composition::{Reason, decode_detailed, text_tracks};
    let Some(mut report) = original("Export4/Native27.mogrt") else { return };
    let baseline = decode(&report).unwrap();
    let end = 75 * 1024;
    report.template.duration = Some(craft_mogrt::Ratio { numerator: 5, denominator: 2 });
    assert_eq!(decode_detailed(&report).unwrap_err().reason, Reason::DurationFrames);
    set_work_area(&mut report, 0, end);
    let trimmed = decode(&report).unwrap();
    assert_eq!(trimmed.layers[0].keys, baseline.layers[0].keys);
    assert_eq!(text_tracks(&report).unwrap().layers[0].positions, baseline.layers[0].positions);
    set_work_area(&mut report, 1024, end + 1024);
    assert_eq!(decode_detailed(&report).unwrap_err().reason, Reason::DurationWorkArea);
    assert!(text_tracks(&report).is_none());
    set_work_area(&mut report, 0, end + 1);
    report.template.duration = Some(craft_mogrt::Ratio { numerator: u64::from(end + 1), denominator: 30720 });
    assert_eq!(decode_detailed(&report).unwrap_err().reason, Reason::DurationWorkArea);
}

#[test]
fn unsupported_sibling_shape_preserves_bound_child_animation_only_in_partial_mode() {
    use craft_mogrt::composition::{Reason, decode_detailed, text_tracks};
    let Some(mut report) = original("Export4/Native27.mogrt") else { return };
    let baseline = decode(&report).unwrap();
    let Some(craft_mogrt::Project::Aep { bytes, .. }) = &mut report.template.project else { panic!("expected AEP") };
    let size = [480_f64.to_be_bytes(), 180_f64.to_be_bytes()].concat();
    let index = bytes.windows(size.len()).position(|b| b == size).unwrap();
    std::sync::Arc::make_mut(bytes)[index..index + 8].copy_from_slice(&20000_f64.to_be_bytes());
    assert_eq!(decode_detailed(&report).unwrap_err().reason, Reason::Shape);
    assert_eq!(craft_mogrt::composition::graphic_tracks(&report).unwrap().layers.len(), 1);
    let partial = text_tracks(&report).unwrap();
    assert_eq!(partial.layers.len(), 1);
    assert_eq!(partial.controls, baseline.controls);
    assert_eq!(partial.layers[0].positions, baseline.layers[0].positions);
    assert_eq!(partial.layers[0].keys, baseline.layers[0].keys);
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
        let summary = craft_mogrt::composition::text_projection_summary(&report);
        if replacement == b"time" || replacement == b"1+20" {
            let recovered = craft_mogrt::composition::text_tracks(&report).unwrap();
            assert_eq!(summary.values().next(), Some(&"projected"));
            if replacement == b"time" {
                assert_eq!(recovered.layers[0].opacities, [(0, 0.), (153600, 5.)]);
            } else {
                assert_eq!(recovered.layers[0].opacity, 21.);
            }
        } else {
            assert_eq!(summary.values().next(), Some(&"expression"));
        }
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
    check(&report, Reason::PanelId);
    report.template.duration.as_mut().unwrap().numerator += 1;
    check(&report, Reason::DurationFrames);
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

#[test]
fn ntsc_equivalence_requires_exact_integral_frame_counts() {
    use craft_mogrt::Ratio;
    use craft_mogrt::composition::{Reason, decode_detailed, text_tracks};
    let Some(mut report) = original("Export4/Native27.mogrt") else { return };
    let mut baseline = decode(&report).unwrap();
    assert_eq!(baseline.key_time_ratio(), (1, 30720));
    baseline.timescale = 100;
    assert_eq!(baseline.key_time_ratio(), (1, 100));
    report.template.frame.as_mut().unwrap().fps = Some(Ratio { numerator: 30000, denominator: 1001 });
    report.template.duration = Some(Ratio { numerator: 5005, denominator: 1000 });
    let c = decode(&report).unwrap();
    assert_eq!(c.key_time_ratio(), (1001, 30720000));
    assert_eq!(c.layers[0].keys, baseline.layers[0].keys);
    assert_eq!(text_tracks(&report).unwrap().key_time_ratio(), c.key_time_ratio());
    for numerator in [5004, 5006, 8008] {
        report.template.duration.as_mut().unwrap().numerator = numerator;
        assert_eq!(decode_detailed(&report).unwrap_err().reason, Reason::DurationFrames);
    }
    report.template.duration.as_mut().unwrap().numerator = 5005;
    set_work_area(&mut report, 1024, 153600);
    assert_eq!(decode_detailed(&report).unwrap_err().reason, Reason::DurationWorkArea);
}

#[test]
fn explicit_hidden_controller_has_identity_and_style_but_no_visible_track() {
    use craft_mogrt::composition::{panel_summary, text_styles, text_tracks, verified_text_targets};
    let Some(mut report) = original("Export4/Native27.mogrt") else { return };
    let baseline = decode(&report).unwrap();
    let text = baseline.layers[0].id;
    let plate = baseline.layers[1].id;
    assert_eq!(verified_text_targets(&report), baseline.controls);
    let Some(craft_mogrt::Project::Aep { bytes, .. }) = &report.template.project else { panic!("expected AEP") };
    let layer_offset = |id| {
        let file = craft_aep::parse(bytes).unwrap();
        let project = craft_aep::Project::new(&file).unwrap();
        let layer = project.all_items().into_iter().filter_map(|i| i.comp()).find_map(|c| c.layers().find(|l| l.header().unwrap().id == id)).unwrap();
        let body = layer.chunk().child(b"ldta").unwrap().bytes().unwrap();
        body.as_ptr() as usize - bytes.as_ptr() as usize
    };
    let text_offset = layer_offset(text);
    let plate_offset = layer_offset(plate);
    // The existing craft-aep header reader identifies byte 39 as the eye
    // switch, offset 0 as the ID and offset 128 as the layer type.
    let Some(craft_mogrt::Project::Aep { bytes, .. }) = &mut report.template.project else { panic!("expected AEP") };
    std::sync::Arc::make_mut(bytes)[text_offset + 39] &= !1;
    assert_eq!(verified_text_targets(&report), baseline.controls);
    assert!(text_tracks(&report).is_none());
    assert_eq!(craft_mogrt::composition::text_projection_summary(&report).values().next(), Some(&"hidden_without_link"));
    let styles = text_styles(&report);
    assert!(matches!(styles.values().next(),Some(Content::Text{value,size:96.,..}) if value.is_empty()));
    for (at, value) in [(plate_offset, text), (text_offset + 128, 4)] {
        let mut invalid = report.clone();
        let Some(craft_mogrt::Project::Aep { bytes, .. }) = &mut invalid.template.project else { panic!("expected AEP") };
        std::sync::Arc::make_mut(bytes)[at..at + 4].copy_from_slice(&value.to_be_bytes());
        assert_eq!(panel_summary(&invalid), Some((1, 0)));
        assert!(verified_text_targets(&invalid).is_empty());
        assert!(text_styles(&invalid).is_empty());
    }
}

#[test]
fn partial_instances_and_controller_links_follow_only_proven_layer_ids() {
    use craft_aep::{Body, Chunk};
    use craft_mogrt::composition::{text_projection_summary, text_tracks, verified_text_targets};
    fn bytes<'a>(c: &'a mut Chunk<'_>, tag: &[u8; 4]) -> &'a mut [u8] {
        let n = c.children_mut().iter_mut().find(|n| n.is(tag)).unwrap();
        let Body::Data(data) = &mut n.body else { panic!("expected data") };
        data.to_mut()
    }
    fn list<'a>(c: &'a mut Chunk<'static>, tag: &[u8; 4]) -> Option<&'a mut Chunk<'static>> {
        if c.is_list(tag) {
            return Some(c);
        }
        c.children_mut().iter_mut().find_map(|n| list(n, tag))
    }
    fn copy_layer(c: &mut Chunk<'static>, text: bool, count: usize) -> bool {
        let Body::List { children, .. } = &mut c.body else { return false };
        let i = children.iter().position(|n| n.child(b"ldta").and_then(|h| h.bytes()).is_some_and(|b| b[131] == if text { 3 } else { 0 }));
        let Some(i) = i else { return children.iter_mut().any(|n| copy_layer(n, text, count)) };
        let mut copy = children[i].clone();
        if text {
            bytes(&mut children[i], b"ldta")[39] &= !1;
            let input = list(list(&mut children[i], b"btds").unwrap(), b"tdbs").unwrap();
            bytes(input, b"tdb4")[120] = 1;
            let Body::List { children: attrs, .. } = &mut input.body else { panic!() };
            attrs.push(Chunk::data(*b"Utf8", b"value.toString();".to_vec()));
            let prop = list(list(&mut copy, b"btds").unwrap(), b"tdbs").unwrap();
            bytes(prop, b"tdb4")[120] = 1;
            let Body::List { children: fields, .. } = &mut prop.body else { panic!() };
            fields.push(Chunk::data(*b"Utf8", b"thisComp.layer(1).text.sourceText".to_vec()));
        }
        if !text && count == 2 {
            bytes(&mut copy, b"ldta")[132..136].copy_from_slice(&999_u32.to_be_bytes());
        }
        for k in 0..count {
            bytes(&mut copy, b"ldta")[..4].copy_from_slice(&(200 + k as u32).to_be_bytes());
            children.insert(i + 1 + k, copy.clone());
        }
        true
    }
    let Some(original) = original("Export4/Native27.mogrt") else { return };
    let controller = verified_text_targets(&original);
    for (text, count, expected) in [
        (true, 1, "projected_dependent"),
        (true, 2, "projected_dependents"),
        (true, 17, "dependent_limit"),
        (false, 1, "projected_instances"),
        (false, 2, "partial_instances"),
        (false, 16, "repeated_source"),
    ] {
        let mut report = original.clone();
        let Some(craft_mogrt::Project::Aep { bytes, .. }) = &mut report.template.project else { panic!() };
        let mut f = craft_aep::parse(bytes).unwrap().into_owned();
        assert!(f.chunks.iter_mut().any(|n| copy_layer(n, text, count)));
        *bytes = craft_aep::write(&f).unwrap().into();
        assert!(decode(&report).is_err());
        assert_eq!(verified_text_targets(&report), controller);
        assert_eq!(text_projection_summary(&report).values().next(), Some(&expected));
        if !text && count == 2 {
            let c = text_tracks(&report).unwrap();
            assert_eq!(c.layers.len(), 1);
            assert_eq!(c.layers[0].keys.len(), 2);
        } else if text && count == 2 {
            let c = text_tracks(&report).unwrap();
            assert_eq!(c.layers.len(), 2);
            let id = controller.values().next().unwrap().layer;
            assert!(c.layers.iter().all(|l| l.id == id && l.keys.len() == 2));
        } else if count == 1 {
            let c = text_tracks(&report).unwrap();
            assert_eq!(c.layers.len(), if text { 1 } else { 2 });
            for l in c.layers {
                assert_eq!(l.id, c.controls.values().next().unwrap().layer);
                assert_eq!(l.keys.len(), 2);
                if text {
                    assert_eq!(l.id, 200);
                }
            }
        } else {
            assert!(text_tracks(&report).is_none());
        }
    }
}

#[test]
fn identical_frame_counts_preserve_the_exact_key_clock() {
    use craft_mogrt::composition::{Reason, decode_detailed, text_tracks};
    let Some(mut report) = original("Export4/Native27.mogrt") else { return };
    let baseline = decode(&report).unwrap();
    report.template.duration = Some(craft_mogrt::Ratio { numerator: 153599, denominator: 30720 });
    let rounded = decode_detailed(&report).unwrap();
    assert_eq!(rounded.timescale, baseline.timescale);
    assert_eq!(rounded.layers[0].positions, baseline.layers[0].positions);
    assert_eq!(text_tracks(&report).unwrap().layers[0].keys, baseline.layers[0].keys);
    report.template.duration.as_mut().unwrap().numerator = 152576;
    assert_eq!(decode_detailed(&report).unwrap_err().reason, Reason::DurationFrames);
    report.template.duration.as_mut().unwrap().numerator = 153599;
    report.template.frame.as_mut().unwrap().fps = Some(craft_mogrt::Ratio { numerator: 24, denominator: 1 });
    assert_eq!(decode_detailed(&report).unwrap_err().reason, Reason::DurationClock);
    assert!(text_tracks(&report).is_none());
}

#[test]
fn original_opacity_projects_clamped_segments_and_preserves_strict_rejection() {
    use craft_aep::{Body, Chunk};
    fn substitute(c: &mut Chunk<'static>, expr: &str) -> bool {
        if c.is(b"Utf8") && c.bytes() == Some(b"62.5") {
            c.body = Body::Data(expr.as_bytes().to_vec().into());
            return true;
        }
        c.children_mut().iter_mut().any(|v| substitute(v, expr))
    }
    let Some(source) = original("Export5/Expression28.mogrt") else { return };
    for (formula, expected) in [
        ("time < 1 ? 0 : 80", vec![(30719, 0.), (30720, 80.)]),
        ("linear(time, 1, 3, 0, 90);", vec![(30720, 0.), (92160, 90.)]),
        ("clamp(time*50, 10, 90)", vec![(6144, 10.), (55296, 90.)]),
        ("linear(time,1,3,0,120)", vec![]),
        ("linear(time,1,3,0,90);alert()", vec![]),
    ] {
        let mut report = source.clone();
        let Some(craft_mogrt::Project::Aep { bytes, .. }) = &mut report.template.project else { panic!() };
        let mut f = craft_aep::parse(bytes).unwrap().into_owned();
        assert!(f.chunks.iter_mut().any(|v| substitute(v, formula)));
        *bytes = craft_aep::write(&f).unwrap().into();
        assert!(decode(&report).is_err());
        let c = craft_mogrt::composition::text_tracks(&report);
        if expected.is_empty() {
            assert!(c.is_none());
        } else {
            assert_eq!(c.unwrap().layers[0].opacities, expected);
        }
    }
}

#[test]
fn original_text_position_ramp_retains_exact_composition_clock() {
    use craft_aep::{Body, Chunk, PropNode};
    fn inject(c: &mut Chunk<'static>, target: &Chunk<'static>, expr: &[u8]) -> bool {
        if c != target {
            return c.children_mut().iter_mut().any(|v| inject(v, target, expr));
        }
        let Body::List { children, .. } = &mut c.body else { panic!() };
        let Body::Data(b) = &mut children.iter_mut().find(|v| v.is(b"tdb4")).unwrap().body else { panic!() };
        b.to_mut()[120] = 1;
        children.push(Chunk::data(*b"Utf8", expr.to_vec()));
        true
    }
    let Some(mut report) = original("Export5/Expression28.mogrt") else { return };
    let Some(craft_mogrt::Project::Aep { bytes, composition_hint, .. }) = &mut report.template.project else { panic!() };
    let mut f = craft_aep::parse(bytes).unwrap().into_owned();
    let p = craft_aep::Project::new(&f).unwrap();
    let comp = p.all_items().into_iter().filter_map(|i| i.comp()).find(|c| c.name() == *composition_hint).unwrap();
    let l = comp.layers().find(|l| l.text_document().is_some()).unwrap();
    let PropNode::Property(prop) = l.properties().unwrap().find(&["ADBE Transform Group", "ADBE Position"]).unwrap() else { panic!() };
    let target = prop.chunk().as_chunk().unwrap().clone().into_owned();
    let mut extra = f.clone();
    assert!(extra.chunks.iter_mut().any(|v| inject(v, &target, b"wiggle(1,2)")));
    assert!(f.chunks.iter_mut().any(|v| inject(v, &target, b"linear(time,0.5,2,[100,200],[600,400])")));
    *bytes = craft_aep::write(&f).unwrap().into();
    assert!(decode(&report).is_err());
    let c = craft_mogrt::composition::text_tracks(&report).unwrap();
    assert_eq!(c.layers[0].positions, [(15360, [100., 200.]), (61440, [600., 400.])]);
    assert!(!c.layers[0].omitted_animation());
    let Some(craft_mogrt::Project::Aep { bytes, .. }) = &mut report.template.project else { panic!() };
    *bytes = craft_aep::write(&extra).unwrap().into();
    assert!(decode(&report).is_err());
    let partial = craft_mogrt::composition::text_tracks(&report).unwrap();
    assert!(partial.layers[0].positions.is_empty());
    assert!(partial.layers[0].omitted_animation());
}

#[test]
fn graphic_projection_keeps_verified_plates_in_source_order() {
    use craft_mogrt::composition::{graphic_tracks, text_tracks};
    let Some(r) = original("Export4/Native27.mogrt") else { return };
    let c = graphic_tracks(&r).unwrap();
    let all = decode(&r).unwrap();
    assert_eq!(text_tracks(&r).unwrap().layers.len(), 1);
    assert!(c.layers.iter().any(|l| matches!(l.content, Content::Rectangle { .. })));
    let ids = |x: &craft_mogrt::composition::Composition| x.layers.iter().map(|l| (l.composition, l.id)).collect::<Vec<_>>();
    assert_eq!(ids(&c), ids(&all));
}

#[test]
fn original_gradient_calibration_separates_color_and_transparency() {
    let Some(dir) = corpus::pinned(Some("CRAFT_MOGRT_GRADIENT"), include_str!("gradients.tsv")) else { return };
    for name in ["Control67", "Prism67", "Alpha67"] {
        let bytes = std::fs::read(dir.join(format!("{name}.mogrt"))).unwrap();
        let r = read(bytes.into(), &Options::default()).unwrap();
        let c = craft_mogrt::composition::graphic_tracks_with_metrics(&r, |_, _, _, _| None).unwrap();
        let shape = c.layers.iter().find(|l| l.vector_gradient().is_some()).unwrap();
        let (radial, start, end, rgb) = shape.vector_gradient().unwrap();
        assert!(!radial);
        assert_eq!(end[0] - start[0], 1600.);
        if name == "Control67" {
            assert_eq!(shape.vector_gradient_status(), Some("gradient_default"));
            assert_eq!(rgb.len(), 2);
            continue;
        }
        assert_eq!(rgb.len(), 4);
        assert_eq!(rgb[0].1, [1., 0., 0., 1.]);
        assert_eq!(rgb[1].1, [0., 1., 0., 1.]);
        assert_eq!(rgb[3].1, [0., 0., 1., 1.]);
        assert!((rgb[2].1[1] - 149. / 255.).abs() < 1e-6);
        let alpha = shape.vector_alpha_stops();
        assert_eq!(alpha.len(), 4);
        let positions = if name == "Alpha67" { [0., 0.23, 0.70, 1.] } else { [0., 0.40, 0.65, 1.] };
        let levels = if name == "Alpha67" { [1., 0.6, 0.25, 0.75] } else { [1.; 4] };
        for i in 0..4 {
            assert!((rgb[i].0 - [0., 0.40, 0.65, 1.][i]).abs() < 1e-6);
            assert!((alpha[i].0 - positions[i]).abs() < 1e-6);
            assert!((alpha[i].1 - levels[i]).abs() < 1e-6);
        }
    }
}
