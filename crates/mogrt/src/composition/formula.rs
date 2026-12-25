//! Closed-form interpolation for a bounded, non-executable expression subset.
//! Breakpoints are in composition seconds, converted once to native time.
use super::literal::{affine, decimal};
use craft_aep::CompHeader;

pub(super) fn body(raw: &[u8]) -> Option<&str> {
    if raw.len() > 512 {
        return None;
    }
    let text = std::str::from_utf8(raw).ok()?.trim_ascii();
    Some(text.strip_suffix(';').unwrap_or(text).trim_ascii_end())
}

/// Resolve only standalone clock identifiers. No member lookup is
/// performed beyond the exact entries below, and the bounded grammar must
/// still consume the entire result.
pub(super) fn clock_symbols(s: &str, layer: &craft_aep::LayerHeader, comp: &CompHeader) -> Option<String> {
    if !zero_clock(comp) || comp.time_base.timescale == 0 {
        return None;
    }
    let seconds = |v: craft_aep::Rational| (v.den > 0).then(|| v.num as f64 / v.den as f64);
    let rate = f64::from(comp.time_base.timescale);
    substitute_clock(
        s,
        [
            seconds(layer.in_point()?)?,
            seconds(layer.out_point()?)?,
            seconds(layer.start)?,
            f64::from(comp.duration_units) / rate,
            f64::from(comp.time_base.frame_duration) / rate,
        ],
    )
}

fn substitute_clock(mut s: &str, values: [f64; 5]) -> Option<String> {
    if !s.is_ascii() || s.len() > 512 {
        return None;
    }
    let mut out = String::new();
    while !s.is_empty() {
        let n = s.bytes().take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'$')).count();
        if n == 0 {
            out.push(s.as_bytes()[0] as char);
            s = &s[1..];
            continue;
        }
        let (word, rest) = s.split_at(n);
        s = rest;
        let index = match word {
            "inPoint" | "thisLayer.inPoint" => 0,
            "outPoint" | "thisLayer.outPoint" => 1,
            "startTime" | "thisLayer.startTime" => 2,
            "thisComp.duration" => 3,
            "thisComp.frameDuration" => 4,
            _ => {
                out.push_str(word);
                continue;
            }
        };
        let value = values[index];
        if !value.is_finite() || value.abs() > 100_000. {
            return None;
        }
        let v = format!("{value:.15}");
        out.push_str(v.trim_end_matches('0').trim_end_matches('.'));
    }
    (out.len() <= 512).then_some(out)
}

fn number(s: &str, base: f64) -> Option<f64> {
    match s.trim_ascii() {
        "value" => Some(base),
        x => decimal(x.as_bytes()),
    }
}

fn pair(s: &str, base: [f64; 2]) -> Option<[f64; 2]> {
    if s.trim_ascii() == "value" {
        return Some(base);
    }
    let (x, y) = s.trim_ascii().strip_prefix('[')?.strip_suffix(']')?.split_once(',')?;
    Some([decimal(x.trim_ascii().as_bytes())?, decimal(y.trim_ascii().as_bytes())?])
}

fn unit(t: f64, scale: u32) -> Option<i32> {
    let n = t * f64::from(scale);
    (scale > 0 && (n - n.round()).abs() < 1e-6 && n >= 0. && n <= f64::from(i32::MAX)).then(|| n.round() as i32)
}

fn ramp(s: &str, scale: u32) -> Option<(i32, i32, &str)> {
    let args = s.strip_prefix("linear(")?.strip_suffix(')')?;
    let mut args = args.splitn(4, ',').map(str::trim_ascii);
    if args.next()? != "time" {
        return None;
    }
    let boundary = |v: &str| {
        if v.contains("time") {
            return None;
        }
        let (seconds, _) = affine(v.as_bytes())?;
        unit(seconds, scale)
    };
    let a = boundary(args.next()?)?;
    let b = boundary(args.next()?)?;
    (b > a).then_some((a, b, args.next()?))
}

// Only a literal clock comparison and two scalar or vector literals.
// Use adjacent source ticks to encode a step in a linear track.
fn conditional<T>(s: &str, clock: u32, parse: impl Fn(&str) -> Option<T>) -> Option<Vec<(i32, T)>> {
    let (predicate, choices) = s.split_once('?')?;
    let predicate = predicate.trim_ascii();
    let predicate = if predicate.starts_with('(') { predicate.strip_prefix('(')?.strip_suffix(')')?.trim_ascii() } else { predicate };
    let comparison = predicate.strip_prefix("time")?.trim_ascii_start();
    let (a, b) = choices.split_once(':')?;
    let (a, b, threshold) = if let Some(limit) = comparison.strip_prefix('<') { (a, b, limit) } else { (b, a, comparison.strip_prefix(">=")?) };
    let tick = unit(decimal(threshold.trim_ascii().as_bytes())?, clock)?;
    let (a, b) = (parse(a)?, parse(b)?);
    if tick == 0 {
        return Some(vec![(0, b)]);
    }
    Some(vec![(tick - 1, a), (tick, b)])
}

pub(super) fn scalar(s: &str, base: f64, scale: u32) -> Option<Vec<(i32, f64)>> {
    if s.contains('?') {
        return conditional(s, scale, |v| number(v, base));
    }
    if let Some(args) = s.strip_prefix("clamp(").and_then(|v| v.strip_suffix(')')) {
        let mut parts = args.split(',').map(str::trim_ascii);
        let (y, m) = affine(parts.next()?.as_bytes())?;
        let lo = decimal(parts.next()?.as_bytes())?;
        let hi = decimal(parts.next()?.as_bytes())?;
        if parts.next().is_some() || lo > hi {
            return None;
        }
        if m == 0. {
            return Some(vec![(0, y.clamp(lo, hi))]);
        }
        let (first, last) = if m > 0. { (lo, hi) } else { (hi, lo) };
        let a = unit(((first - y) / m).max(0.), scale)?;
        let b = unit(((last - y) / m).max(0.), scale)?;
        if a == b {
            return Some(vec![(0, last)]);
        }
        return Some(vec![(a, y.clamp(lo, hi)), (b, last)]);
    }
    if let Some(rest) = s.strip_prefix("value") {
        let rest = rest.trim_ascii_start();
        if rest.is_empty() {
            return Some(vec![(0, base)]);
        }
        let (op, rhs) = rest.split_at_checked(1)?;
        let k = decimal(rhs.trim_ascii().as_bytes())?;
        let x = match op {
            "+" => base + k,
            "-" => base - k,
            "*" => base * k,
            "/" if k != 0. => base / k,
            _ => return None,
        };
        return (x.abs() <= 100_000.).then_some(vec![(0, x)]);
    }
    let (a, b, endpoints) = ramp(s, scale)?;
    let (x, y) = endpoints.split_once(',')?;
    Some(vec![(a, number(x, base)?), (b, number(y, base)?)])
}

pub(super) type Motion = Vec<(i32, [f64; 2])>;
pub(super) fn position(s: &str, base: [f64; 2], comp: &CompHeader) -> Option<Motion> {
    if s.contains('?') {
        if !zero_clock(comp) {
            return None;
        }
        return conditional(s, comp.time_base.timescale, |v| pair(v, base));
    }
    if s.starts_with("linear(") {
        if !zero_clock(comp) {
            return None;
        }
        let (a, b, endpoints) = ramp(s, comp.time_base.timescale)?;
        let endpoints = endpoints.trim_ascii();
        let i = if endpoints.starts_with('[') { endpoints.find(']')? + 1 } else { endpoints.find(',')? };
        let (first, last) = endpoints.split_at(i);
        return Some(vec![(a, pair(first, base)?), (b, pair(last.trim_ascii_start().strip_prefix(',')?, base)?)]);
    }
    if (s.contains("time") && zero_clock(comp)) || (s.contains("value[") && !s.contains("time")) {
        let end = i32::try_from(comp.duration_units).ok()?;
        return linear_vector(s, base, comp.time_base.timescale, end);
    }
    let p = if let Some(rest) = s.strip_prefix("value") {
        let offset = pair(rest.trim_ascii_start().strip_prefix('+')?, base)?;
        [base[0] + offset[0], base[1] + offset[1]]
    } else {
        pair(s, base)?
    };
    p.iter().all(|v| v.abs() <= 100_000.).then_some(vec![(0, p)])
}
fn linear_vector(s: &str, base: [f64; 2], clock: u32, end: i32) -> Option<Motion> {
    if end <= 0 || clock == 0 {
        return None;
    }
    let (bias, sign, v) = if let Some(rest) = s.strip_prefix("value") {
        let (op, rhs) = rest.trim_ascii_start().split_at_checked(1)?;
        (
            base,
            match op {
                "+" => 1.,
                "-" => -1.,
                _ => return None,
            },
            rhs.trim_ascii_start(),
        )
    } else {
        ([0., 0.], 1., s)
    };
    let (x, y) = v.strip_prefix('[')?.strip_suffix(']')?.split_once(',')?;
    let delta = [axis(x.trim_ascii(), base)?, axis(y.trim_ascii(), base)?];
    let mut curve = vec![];
    for t in [0, end] {
        let seconds = f64::from(t) / f64::from(clock);
        let p = [0, 1].map(|i| bias[i] + sign * (delta[i].0 + delta[i].1 * seconds));
        if p.iter().any(|n| n.abs() > 100_000.) {
            return None;
        }
        curve.push((t, p));
    }
    if curve[0].1 == curve[1].1 {
        curve.truncate(1);
    }
    Some(curve)
}

fn axis(expr: &str, base: [f64; 2]) -> Option<(f64, f64)> {
    let Some(rest) = expr.strip_prefix("value[") else {
        return affine(expr.as_bytes());
    };
    let (index, rest) = rest.split_once(']')?;
    let value = match index {
        "0" => base[0],
        "1" => base[1],
        _ => return None,
    };
    let rest = rest.trim_ascii_start();
    if rest.is_empty() {
        return Some((value, 0.));
    }
    if !rest.starts_with(['+', '-']) || rest.starts_with("++") || rest.starts_with("--") {
        return None;
    }
    let (constant, slope) = affine(rest.as_bytes())?;
    Some((value + constant, slope))
}

pub(super) fn zero_clock(comp: &CompHeader) -> bool {
    comp.display_start.is_some_and(|v| v.num == 0 && v.den > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clock_symbols_only_replace_complete_atoms() {
        let bind = |s| substitute_clock(s, [0.25, 3., 0.1, 6., 0.04]);
        assert_eq!(bind("time - thisLayer.inPoint").as_deref(), Some("time - 0.25"));
        assert_eq!(bind("thisComp.duration-thisComp.frameDuration").as_deref(), Some("6-0.04"));
        assert_eq!(bind("inPoint2+other.outPoint+foo.startTime").as_deref(), Some("inPoint2+other.outPoint+foo.startTime"));
        let ramp = bind("linear(time,inPoint,outPoint,0,100)").and_then(|s| scalar(&s, 0., 100));
        assert_eq!(ramp, Some(vec![(25, 0.), (300, 100.)]));
        assert_eq!(bind("linear(time,inPoint,inPoint + 0.5,0,60)").and_then(|s| scalar(&s, 0., 100)), Some(vec![(25, 0.), (75, 60.)]));
        assert!(bind("time-inPoint;run()").and_then(|v| affine(v.as_bytes())).is_none());
    }
    #[test]
    fn linear_vector_is_bounded_and_uses_the_composition_clock() {
        assert_eq!(linear_vector("value + [time * 50, -2*time]", [10., 20.], 30, 60), Some(vec![(0, [10., 20.]), (60, [110., 16.])]));
        assert_eq!(linear_vector("[value[0]+5*time, value[1]]", [1., 2.], 30, 60), Some(vec![(0, [1., 2.]), (60, [11., 2.])]));
        for bad in
            ["[value[0]++,value[1]]", "[value[2],0]", "[time,foo()]", "[time,3,4]", "[time, time*time]", "[time*75000,0]", "value + [time,0];x()"]
        {
            assert!(linear_vector(bad, [0., 0.], 30, 60).is_none());
        }
    }
    #[test]
    fn conditional_clock_does_not_fade_between_branches() {
        assert_eq!(scalar("time < 0.5 ? 0 : value", 70., 100), Some(vec![(49, 0.), (50, 70.)]));
        assert_eq!(scalar("(time >= 1) ? 20 : 80", 0., 100), Some(vec![(99, 80.), (100, 20.)]));
        assert!(scalar("time < 1 ? 0 : run()", 0., 100).is_none());
        assert!(scalar("time < 1 ? 0 : 1 : 2", 0., 100).is_none());
    }
    #[test]
    fn only_exact_breakpoints_and_bounded_inputs() {
        assert_eq!(scalar("linear(time, 0.5, 2, value, 75)", 25., 100), Some(vec![(50, 25.), (200, 75.)]));
        assert_eq!(scalar("clamp(100-time*50,0,80)", 0., 100), Some(vec![(40, 80.), (200, 0.)]));
        assert_eq!(scalar("value / 2", 80., 100), Some(vec![(0, 40.)]));
        for bad in [
            "value/0",
            "linear(time,0,0,1,2)",
            "linear(time,0.001,1,2,3)",
            "clamp(time,5,1)",
            "clamp(time,1,2,3)",
            "value;run()",
            "linear(time,0,1,1,9);foo()",
        ] {
            assert!(scalar(bad, 10., 100).is_none(), "{bad}");
        }
    }
}
