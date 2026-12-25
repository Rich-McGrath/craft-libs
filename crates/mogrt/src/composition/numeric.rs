//! Pure scalar formula projection over the source frame clock.
//! The only external inputs are bounded typed tracks. No script runtime,
//! I/O, dynamic calls, user functions or iteration over expression text.
use super::{Reference, Track, decimal, reference};
type Values = Vec<f64>;

struct Formula<'a, 'b, F> {
    rest: &'a str,
    budget: u16,
    inputs: Vec<(&'a str, Values)>,
    times: &'b [(i32, f64)],
    step: f64,
    lookup: F,
}

pub(super) fn at(track: &Track, t: i32) -> Option<f64> {
    let i = track.partition_point(|p| p.0 < t);
    let &(a, x) = track.get(i.saturating_sub(1))?;
    let Some(&(b, y)) = track.get(i) else { return Some(x) };
    if i == 0 || b == t {
        return Some(y);
    }
    Some(x + (y - x) * ((f64::from(t) - f64::from(a)) / (f64::from(b) - f64::from(a))))
}
fn checked(v: Values) -> Option<Values> {
    v.iter().all(|n| n.abs() <= 1e9).then_some(v)
}
fn binary(op: &str, a: f64, b: f64) -> Option<f64> {
    let flag = |x: bool| if x { 1. } else { 0. };
    Some(match op {
        "&&" => {
            if a != 0. {
                b
            } else {
                a
            }
        }
        "||" => {
            if a != 0. {
                a
            } else {
                b
            }
        }
        "+" => a + b,
        "-" => a - b,
        "*" => a * b,
        "/" if b != 0. => a / b,
        "%" if b != 0. => a % b,
        "<" => flag(a < b),
        ">" => flag(a > b),
        "<=" => flag(a <= b),
        ">=" => flag(a >= b),
        "==" => flag(a == b),
        "!=" => flag(a != b),
        _ => return None,
    })
}
fn call(name: &str, v: &[f64], step: f64) -> Option<f64> {
    Some(match (name, v) {
        ("Math.min", [a, b]) => a.min(*b),
        ("Math.max", [a, b]) => a.max(*b),
        ("Math.abs", [a]) => a.abs(),
        ("Math.round", [a]) => (a + 0.5).floor(),
        ("Math.floor", [a]) => a.floor(),
        ("Math.ceil", [a]) => a.ceil(),
        ("Math.sin", [a]) => a.sin(),
        ("Math.cos", [a]) => a.cos(),
        ("framesToTime", [n]) => n * step,
        ("clamp", [x, lo, hi]) if lo <= hi => x.clamp(*lo, *hi),
        (op @ ("ease" | "linear"), [x, a, b]) => call(op, &[*x, 0., 1., *a, *b], step)?,
        (op @ ("ease" | "linear"), [x, lo, hi, a, b]) if hi > lo => {
            let t = ((x - lo) / (hi - lo)).clamp(0., 1.);
            let u = if op == "linear" { t } else { t * t * (3. - 2. * t) };
            a + (b - a) * u
        }
        _ => return None,
    })
}

impl<'a, F: FnMut(Reference<'a>) -> Option<Track>> Formula<'a, '_, F> {
    fn take(&mut self, s: &str) -> bool {
        self.rest = self.rest.trim_ascii_start();
        let Some(tail) = self.rest.strip_prefix(s) else { return false };
        self.rest = tail.trim_ascii_start();
        true
    }
    fn name(&mut self) -> Option<&'a str> {
        let n = self.rest.as_bytes().iter().take_while(|c| c.is_ascii_alphanumeric() || **c == b'_' || **c == b'.').count();
        if n == 0 || n > 80 {
            return None;
        }
        let (key, tail) = self.rest.split_at(n);
        self.rest = tail.trim_ascii_start();
        Some(key)
    }
    fn atom(&mut self, d: u8) -> Option<Values> {
        if d > 16 {
            return None;
        }
        self.budget = self.budget.checked_sub(1)?;
        if self.take("(") {
            let v = self.expr(0, d + 1)?;
            return self.take(")").then_some(v);
        }
        if self.take("!") {
            return Some(self.atom(d + 1)?.into_iter().map(|x| if x == 0. { 1. } else { 0. }).collect());
        }
        if self.take("-") {
            return Some(self.atom(d + 1)?.into_iter().map(|n| -n).collect());
        }
        if let Some((r, rest)) = reference(self.rest) {
            let keys = (self.lookup)(r)?;
            self.rest = rest;
            return self.times.iter().map(|(t, _)| at(&keys, *t)).collect();
        }
        let name = self.name()?;
        if name == "value" && self.take("[") {
            let component = match self.name()? {
                "0" => "value.x",
                "1" => "value.y",
                _ => return None,
            };
            if !self.take("]") {
                return None;
            }
            return self.inputs.iter().find(|(n, _)| *n == component).map(|(_, v)| v.clone());
        }
        if self.take("(") {
            let mut args = vec![self.expr(0, d + 1)?];
            while self.take(",") {
                if args.len() >= 5 {
                    return None;
                }
                args.push(self.expr(0, d + 1)?);
            }
            if !self.take(")") {
                return None;
            }
            let mut a = [0.; 5];
            return checked(
                (0..self.times.len())
                    .map(|i| {
                        for (j, v) in args.iter().enumerate() {
                            a[j] = v[i];
                        }
                        call(name, &a[..args.len()], self.step)
                    })
                    .collect::<Option<_>>()?,
            );
        }
        if let Some(x) = decimal(name.as_bytes()) {
            return Some(vec![x; self.times.len()]);
        }
        match name {
            "time" => Some(self.times.iter().map(|p| p.1).collect()),
            "Math.PI" => Some(vec![std::f64::consts::PI; self.times.len()]),
            _ => self.inputs.iter().find(|(n, _)| *n == name).map(|(_, v)| v.clone()),
        }
    }
    fn expr(&mut self, min: u8, d: u8) -> Option<Values> {
        let mut x = self.atom(d)?;
        loop {
            let ops = [
                ("||", 1),
                ("&&", 2),
                ("==", 3),
                ("!=", 3),
                ("<=", 4),
                (">=", 4),
                ("<", 4),
                (">", 4),
                ("+", 5),
                ("-", 5),
                ("*", 6),
                ("/", 6),
                ("%", 6),
            ];
            let Some((op, rank)) = ops.into_iter().find(|(op, r)| *r >= min && self.rest.starts_with(*op)) else { break };
            self.take(op);
            let y = self.expr(rank + 1, d + 1)?;
            for (a, b) in x.iter_mut().zip(y) {
                *a = binary(op, *a, b)?;
            }
            x = checked(x)?;
        }
        if min == 0 && self.take("?") {
            let yes = self.expr(0, d + 1)?;
            if !self.take(":") {
                return None;
            }
            let no = self.expr(0, d + 1)?;
            for (i, a) in x.iter_mut().enumerate() {
                *a = if *a != 0. { yes[i] } else { no[i] };
            }
        }
        Some(x)
    }
    fn branch(&mut self, depth: u8) -> Option<(Option<&'a str>, Values)> {
        if depth > 8 {
            return None;
        }
        let block = self.take("{");
        let count = self.inputs.len();
        if block {
            self.declarations()?;
        }
        let result = if self.rest.strip_prefix("if").is_some_and(|s| s.trim_ascii_start().starts_with('(')) {
            self.take("if");
            if !self.take("(") {
                return None;
            }
            let cond = self.expr(0, 0)?;
            if !self.take(")") {
                return None;
            }
            let (yes_name, mut yes) = self.branch(depth + 1)?;
            let (no_name, no) = if self.take("else") {
                self.branch(depth + 1)?
            } else {
                let v = self.inputs.iter().find(|(n, _)| Some(*n) == yes_name)?;
                (yes_name, v.1.clone())
            };

            for (i, v) in yes.iter_mut().enumerate() {
                if cond[i] == 0. {
                    *v = no[i];
                }
            }
            (if yes_name == no_name { yes_name } else { None }, yes)
        } else {
            let saved = self.rest;
            let target = self
                .name()
                .filter(|s| !s.contains('.') && !s.starts_with(|c: char| c.is_ascii_digit()) && !self.rest.starts_with("==") && self.take("="));
            if target.is_none() {
                self.rest = saved
            }
            let values = self.expr(0, 0)?;
            self.take(";");
            (target, values)
        };
        if block && !self.take("}") {
            return None;
        }
        self.inputs.truncate(count);
        Some(result)
    }
    fn declarations(&mut self) -> Option<()> {
        loop {
            let before = self.rest;
            let _ = self.take("var ") || self.take("let ") || self.take("const ");
            let Some(key) = self.name() else {
                self.rest = before;
                break;
            };
            if self.rest.starts_with("==") || !self.take("=") {
                self.rest = before;
                break;
            }
            if key.contains('.')
                || key.starts_with(|c: char| c.is_ascii_digit())
                || matches!(key, "time" | "value" | "thisComp" | "thisLayer" | "effect" | "comp" | "key")
                || self.inputs.len() >= 24
            {
                return None;
            }
            let duplicate = self.inputs.iter().any(|(n, _)| *n == key);
            let v = self.expr(0, 0)?;
            let semi = self.take(";");
            if self.rest.is_empty() || self.rest.starts_with('}') {
                self.rest = before;
                break;
            }
            if duplicate {
                return None;
            }
            if !semi {
                let prefix = before.get(..before.len() - self.rest.len())?;
                if !prefix.trim_end_matches([' ', '\t']).ends_with(['\n', '\r']) {
                    return None;
                }
            }
            self.inputs.push((key, v));
        }
        Some(())
    }
    fn compute(&mut self) -> Option<Values> {
        self.declarations()?;
        let (target, v) = self.branch(0)?;
        self.take(";");
        if let Some(id) = target
            && !self.rest.is_empty()
            && self.name()? != id
        {
            return None;
        }
        self.take(";");
        self.rest.is_empty().then_some(v)
    }
}

pub(super) fn project<'a>(
    s: &'a str,
    clock_spec: (u32, u32, i32),
    issue: &mut Option<&'static str>,
    base: Option<Track>,
    constants: &[(&'a str, f64)],
    lookup: impl FnMut(Reference<'a>) -> Option<Track>,
) -> Option<Track> {
    let (clock, frame, end) = clock_spec;
    *issue = Some("formula_input");
    if clock == 0 || frame == 0 || end <= 0 || s.len() > 4096 || s.contains("++") || s.contains("--") {
        return None;
    }
    let end = u32::try_from(end).ok()?;
    if end.div_ceil(frame) > 511 {
        *issue = Some("formula_span");
        return None;
    }
    let times = (0..end).step_by(frame as usize).chain([end]).map(|i| (i as i32, f64::from(i) / f64::from(clock))).collect::<Vec<_>>();
    let mut f = Formula { rest: s.trim_ascii(), budget: 96, inputs: Vec::new(), times: &times, step: f64::from(frame) / f64::from(clock), lookup };
    for &(name, x) in constants {
        if !x.is_finite() {
            return None;
        }
        f.inputs.push((name, vec![x; times.len()]));
    }
    if let Some(v) = base {
        f.inputs.push(("value", times.iter().map(|(t, _)| at(&v, *t)).collect::<Option<_>>()?));
    }
    let Some(values) = f.compute() else {
        *issue = Some(if f.budget == 0 {
            "formula_budget"
        } else if f.rest.is_empty() {
            "formula_terminal"
        } else {
            match f.rest.as_bytes()[0] {
                b')' | b'(' => "formula_group",
                b'}' | b'{' => "formula_block",
                b';' => "formula_statement",
                b'[' | b']' => "formula_vector",
                b'=' | b'<' | b'>' | b'!' => "formula_condition",
                b',' => "formula_arguments",
                b'+' | b'-' | b'*' | b'/' => "formula_arithmetic",
                _ => "formula_binding",
            }
        });
        return None;
    };
    *issue = None;
    if values.iter().any(|v| v.abs() > 100_000.) {
        return None;
    }
    let mut result = Vec::new();
    for (i, (t, _)) in times.iter().enumerate() {
        if i > 0 && i + 1 < values.len() && (values[i] * 2. - values[i - 1] - values[i + 1]).abs() < 1e-10 && t - times[i - 1].0 == times[i + 1].0 - t
        {
            continue;
        }
        result.push((*t, values[i]));
    }
    Some(result)
}

// Accept a final pair of scalar formulas. Reject unbalanced arguments,
// nested arrays and arbitrary member access. Retain both component clocks.
pub(super) fn pair(
    s: &str,
    clock: (u32, u32, i32),
    base: [f64; 2],
    mut lookup: impl FnMut(Reference<'_>) -> Option<Track>,
) -> Option<crate::composition::formula::Motion> {
    let (prefix, tail) = s.rsplit_once(';').map_or(("", s), |(a, b)| (&s[..a.len() + 1], b));
    let tail = tail.trim_ascii();
    let (tail, add) = if let Some(t) = tail.strip_prefix("value").and_then(|v| v.trim_ascii_start().strip_prefix('+')) {
        (t.trim_ascii_start(), true)
    } else {
        (tail, false)
    };
    let inner = tail.strip_prefix('[')?.strip_suffix(']')?;
    let mut split = None;
    let mut depth = 0usize;
    for (i, ch) in inner.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.checked_sub(1)?,
            ',' if depth == 0 => {
                if split.replace(i).is_some() {
                    return None;
                }
            }
            '[' | ']' => {} // Only value[0] and value[1] are accepted by atom().
            _ => {}
        }
    }
    if depth != 0 {
        return None;
    }
    let i = split?;
    let mut axis = |part: &str, j: usize| {
        let src = format!("{prefix}{part}");
        let mut track = project(&src, clock, &mut None, None, &[("value.x", base[0]), ("value.y", base[1])], &mut lookup)?;
        if add {
            for k in &mut track {
                k.1 += base[j];
            }
        }
        Some(track)
    };
    crate::composition::layers::join_positions(&axis(&inner[..i], 0)?, &axis(&inner[i + 1..], 1)?)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paired_controls_share_one_clock() {
        let v = pair("var s=effect(1)(1); value + [s,linear(time,0,1,10,20)]", (100, 25, 100), [20., 40.], |_| Some(vec![(0, 5.), (100, 10.)]));
        assert_eq!(v, Some(vec![(0, [25., 50.]), (100, [30., 60.])]));
        assert_eq!(pair("x=value[0]; [x+time,value[1]*2]", (100, 25, 100), [5., 4.], |_| None), Some(vec![(0, [5., 8.]), (100, [6., 8.])]));
        assert!(pair("[value[2],value[1]]", (100, 25, 100), [0.; 2], |_| None).is_none());
        assert!(pair("[1,2,3]", (100, 1, 100), [0.; 2], |_| None).is_none());
    }
    #[test]
    fn frame_clock_dependencies_and_limits() {
        let run = |s: &str| project(s, (100, 25, 100), &mut None, Some(vec![(0, 2.)]), &[], |_| Some(vec![(0, 4.), (100, 8.)]));
        let v = run("var a = 2 * value; t = time + 1; ease(t,1,2,0,a)").unwrap_or_default();
        assert_eq!(v.first(), Some(&(0, 0.)));
        assert_eq!(v.get(1), Some(&(25, 0.625)));
        assert_eq!(v.last(), Some(&(100, 4.)));
        assert_eq!(run("time < 0.5 ? 1 : 4"), Some(vec![(0, 1.), (25, 1.), (50, 4.), (100, 4.)]));
        assert_eq!(run("var x=effect('speed')(1); x*2+1"), Some(vec![(0, 9.), (100, 17.)]));
        assert_eq!(run("if (time < 0.5) {t=1;} else {t=4;} t;"), run("time<0.5?1:4"));
        assert_eq!(run("if (time < 0.5) 1; else if(time<1) 4; else 4;"), run("time<0.5?1:4"));
        assert_eq!(run("if(time >= 0 && time <= 1){var n=1; if (time < 0.5){linear(time,0,1,n,n)}else{4}}else{value}"), run("time<0.5?1:4"));
        assert_eq!(run("a=2; if(a>0 && !0){x=linear(time,0,1,1,3);}else{value;}"), run("1 + time*2"));
        assert_eq!(run("t=value; if(time<0.5){t=1;} t"), run("time<0.5?1:value"));
        for bad in ["time;alert(1)", "1/0", "a=b;b=1;a", "effect(0)(1)", "value++", "Math.random()", "let x=1; x=2; x", "1?1:bad()", "time.foo"] {
            assert!(run(bad).is_none())
        }
        assert!(project("time", (600, 1, 600), &mut None, None, &[], |_| None).is_none());
        assert!(run(&format!("{}1{}", "(".repeat(100), ")".repeat(100))).is_none());
    }
}
