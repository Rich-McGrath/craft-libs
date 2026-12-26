//! Original Transform68 exports. Geometry2 points use canvas fractions,
//! opacity uses percent, and uniform scale takes its value from height.
use super::{Layer, controllers};
use craft_aep::{CompHeader, EffectParam, ParamValue as V, Project};

struct Transform {
    anchor: [f64; 2],
    position: [f64; 2],
    scale: f64,
    sin: f64,
    cos: f64,
}
impl Transform {
    fn point(&self, [mut x, mut y]: [f64; 2], vector: bool) -> [f64; 2] {
        let mut offset = [0.; 2];
        if !vector {
            x -= self.anchor[0];
            y -= self.anchor[1];
            offset = self.position;
        }
        [offset[0] + self.scale * (self.cos * x - self.sin * y), offset[1] + self.scale * (self.sin * x + self.cos * y)]
    }
    fn vertex(&self, v: &mut [f64; 6]) {
        for i in [0, 2, 4] {
            let [x, y] = self.point([v[i], v[i + 1]], i != 0);
            v[i] = x;
            v[i + 1] = y;
        }
    }
    fn apply(&self, l: &mut Layer) {
        for m in &mut l.masks {
            for (_, vertices) in &mut m.keys {
                for vertex in vertices {
                    self.vertex(vertex);
                }
            }
            m.feather *= self.scale;
            m.expansion *= self.scale;
            for (_, [_, f, e]) in &mut m.edges {
                *f *= self.scale;
                *e *= self.scale;
            }
        }
        if let Some(g) = &mut l.literal.vector_gradient {
            g.1 = self.point(g.1, false);
            g.2 = self.point(g.2, false);
        }
        if let super::Content::Rectangle { width, .. } = &mut l.content {
            *width *= self.scale;
        }
    }
}
fn field<'b, 'f, 'a>(params: &'b [EffectParam<'f, 'a>], id: &str) -> Option<&'b EffectParam<'f, 'a>> {
    let mut fields = params.iter().filter(|p| p.match_name.strip_prefix("ADBE Geometry2-") == Some(id));
    let first = fields.next()?;
    fields.next().is_none().then_some(first)
}
fn geometry(p: &[EffectParam<'_, '_>], h: &CompHeader, driven: Option<f64>, width: Option<f64>) -> Option<Transform> {
    let value = |id| {
        let f = field(p, id)?;
        if f.is_animated() || f.stored().is_some_and(|v| v.expression_enabled() == Some(true)) {
            return None;
        }
        f.value()
    };
    let num = |id| match value(id)? {
        V::Number(v) if v.is_finite() => Some(v),
        _ => None,
    };
    let point = |id| {
        let V::Point([x, y]) = value(id)? else { return None };
        let xy = [x * f64::from(h.width), y * f64::from(h.height)];
        xy.iter().all(|v| v.abs() <= 32768.).then_some(xy)
    };
    let scale = driven.or_else(|| num("0003"))?;
    let V::Bool(uniform) = value("0011")? else { return None };
    if !(0.0..=1000.).contains(&scale) || (!uniform && width.or_else(|| num("0004"))? != scale) || num("0005")? != 0. {
        return None;
    }
    let (sin, cos) = num("0007")?.to_radians().sin_cos();
    Some(Transform { anchor: point("0001")?, position: point("0002")?, scale: scale / 100., sin, cos })
}

pub(super) fn apply<'f, 'a>(
    p: &Project<'f, 'a>,
    source: craft_aep::Layer<'f, 'a>,
    h: &CompHeader,
    delay: i32,
    l: &mut Layer,
    duration: craft_aep::Rational,
) -> Result<(), super::Reason> {
    let effects = source.effects();
    let mut transforms = effects.iter().filter(|f| f.enabled() == Some(true) && f.match_name() == "ADBE Geometry2");
    let Some(fx) = transforms.next() else { return Ok(()) };
    if transforms.next().is_some() {
        l.literal.fx_channels.insert("shape_transform_stack");
        return Ok(());
    }
    let params = p.effect_params(fx);
    let mut tags = vec![];
    let mut scale_track = |id| {
        let f = field(&params, id)?;
        let s = f.stored().filter(|s| s.is_animated() || s.expression_enabled() == Some(true))?;
        tags.push(if s.is_animated() { "shape_effect_keyed" } else { "shape_effect_expression" });
        let track = controllers::transform_percent(p, source, h, s, delay, l, &mut tags);
        if track.is_none() {
            tags.push("shape_effect_unresolved");
        }
        track.filter(|k| !k.is_empty() && k.iter().all(|x| (0.0..=1000.).contains(&x.1)))
    };
    let scales = scale_track("0003");
    let widths = scale_track("0004");
    l.literal.fx_channels.extend(tags);
    let independent = field(&params, "0011").is_some_and(|f| matches!(f.value(), Some(V::Bool(false))));
    let equal = !independent || scales == widths;
    if independent {
        l.literal.fx_channels.insert("shape_scale_independent");
    }
    if equal && let Some(mut tr) = geometry(&params, h, scales.as_ref().map(|k| k[0].1), widths.as_ref().map(|k| k[0].1)) {
        if let Some(keys) = scales {
            if keys.iter().any(|k| k.1 != keys[0].1) || keys[0].1 == 0. {
                super::graph::effect_scale(l, tr.position, keys, h, duration)?;
                tr.scale = 1.;
                l.literal.fx_channels.insert("shape_transform_scale_keys");
            } else {
                l.literal.fx_channels.insert("shape_transform_scale_link");
            }
        }
        tr.apply(l);
        l.literal.fx_channels.insert("shape_transform_applied");
    } else {
        l.literal.fx_channels.insert("shape_transform_partial");
        for f in &params {
            if f.is_animated() || f.stored().is_some_and(|s| s.expression_enabled() == Some(true)) {
                l.literal.fx_channels.insert(match f.match_name.strip_prefix("ADBE Geometry2-") {
                    Some("0001") => "shape_anchor_dynamic",
                    Some("0002") => "shape_position_dynamic",
                    Some("0003" | "0004") => "shape_scale_dynamic",
                    Some("0007") => "shape_rotation_dynamic",
                    Some("0008") => "shape_alpha_dynamic",
                    _ => "shape_other_dynamic",
                });
            }
        }
    }
    let Some(f) = field(&params, "0008") else { return Ok(()) };
    let mut tags = vec![];
    let keys = if let Some(s) = f.stored() {
        if let Some(condition) = controllers::opacity_gate(p, source, h, s, 0) {
            l.literal.fx_channels.insert(if condition.1 { "shape_switch_on" } else { "shape_switch_off" });
            if !l.literal.switches.contains(&condition) {
                l.literal.switches.push(condition);
            }
            Some(vec![(0, 100.)])
        } else {
            controllers::transform_percent(p, source, h, s, delay, l, &mut tags)
        }
    } else if let Some(V::Number(v)) = f.value() {
        Some(vec![(0, v)])
    } else {
        None
    };
    l.literal.fx_channels.extend(tags);
    let Some(keys) = keys.filter(|k| !k.is_empty() && k.iter().all(|v| (0.0..=100.).contains(&v.1))) else {
        l.literal.fx_channels.insert("shape_transform_opacity_unresolved");
        return Ok(());
    };
    let frames = if keys.len() == 1 { &[][..] } else { &keys };
    if super::graph::inherit_opacity(l, keys[0].1, frames).is_some() {
        l.literal.fx_channels.insert("shape_transform_opacity");
    } else {
        l.literal.fx_channels.insert("shape_transform_opacity_overlap");
    }
    Ok(())
}
#[test]
fn shape_effect_rotates_handles_without_translating_them() {
    let tr = Transform { anchor: [10., 20.], position: [70., 90.], scale: 0.5, sin: 1., cos: 0. };
    let mut v = [12., 24., 4., 6., -4., 8.];
    tr.vertex(&mut v);
    assert_eq!(v, [68., 91., -3., 2., -4., -2.]);
}

#[test]
fn original_transform_effect_projects_shape_and_opacity() {
    let Some(dir) = craft_testkit::corpus::pinned(Some("CRAFT_MOGRT_TRANSFORM"), include_str!("../../tests/it/transforms.tsv")) else { return };
    for (name, alpha) in [("Initial", 100.), ("Static", 35.), ("Keys", 30.), ("Expression", 40.), ("ScaleKeys", 35.), ("ScaleExpression", 35.)] {
        let bytes = std::fs::read(dir.join(format!("{name}68.aep"))).unwrap();
        let file = craft_aep::parse(&bytes).unwrap();
        let p = Project::new(&file).unwrap();
        let comp = p.all_items().into_iter().find_map(|i| i.comp()).unwrap();
        let h = comp.header().unwrap();
        let source = comp.layers().into_iter().find(|l| !l.effects().is_empty()).unwrap();
        let l = super::layers::convert(&p, source, &h, craft_aep::Rational { num: 3, den: 1 }, true, false, Some((0, 0))).unwrap();
        assert_eq!(l.opacity, alpha, "{name} {:?}", l.literal.fx_channels);
        if name == "Keys" {
            assert_eq!(l.opacities.last(), Some(&(h.time_base.timescale as i32, 70.)));
        }
        if name == "ScaleKeys" {
            assert_eq!(l.keys.last().unwrap().1, 70.);
            assert_eq!(l.scale, 30.);
            assert_eq!(l.position, [960. + 0.7 * 121., 540. + 0.7 * 83.]);
        }
        let g = l.literal.vector_gradient.unwrap();
        let expected = if name == "Initial" {
            [-800., 0.]
        } else {
            let (s, c) = 15f64.to_radians().sin_cos();
            let k = match name {
                "ScaleKeys" => 1.,
                "ScaleExpression" => 0.4,
                _ => 0.75,
            };
            [121. + k * (-842. * c - 17. * s), 83. + k * (-842. * s + 17. * c)]
        };
        for (v, e) in g.1.iter().zip(expected) {
            assert!((*v - e).abs() < 1e-6, "{name} {v} {e}");
        }
    }
}
