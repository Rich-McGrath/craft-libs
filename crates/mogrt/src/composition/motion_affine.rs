//! Closed algebra for scalar x displacement. Resolve only formulas representable
//! in the basis [constant, time, slider, time * slider, authored value].
//! No numeric sampling to guess linearity, property lookups or calls.
type Coeff = [f64; 5];
fn constant(n: f64) -> Coeff {
    [n, 0., 0., 0., 0.]
}
struct Parser<'a> {
    rest: &'a str,
    bindings: Vec<(&'a str, Coeff)>,
    budget: usize,
}
impl<'a> Parser<'a> {
    fn consume(&mut self, prefix: &str) -> bool {
        self.rest = self.rest.trim_ascii_start();
        let Some(tail) = self.rest.strip_prefix(prefix) else { return false };
        self.rest = tail.trim_ascii_start();
        true
    }
    fn name(&mut self) -> Option<&'a str> {
        let n = self.rest.bytes().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'$')).count();
        if n == 0 {
            return None;
        }
        let (word, tail) = self.rest.split_at(n);
        self.rest = tail.trim_ascii_start();
        Some(word)
    }
    fn expression(&mut self, min: u8, depth: u8) -> Option<Coeff> {
        if depth >= 24 {
            return None;
        }
        self.budget = self.budget.checked_sub(1)?;
        let mut x = if self.consume("(") {
            let group = self.expression(0, depth + 1)?;
            if !self.consume(")") {
                return None;
            }
            group
        } else if self.consume("-") {
            self.expression(3, depth + 1)?.map(|n| -n)
        } else if self.consume("@") {
            [0., 0., 1., 0., 0.]
        } else {
            match self.name()? {
                "time" => [0., 1., 0., 0., 0.],
                "value" => [0., 0., 0., 0., 1.],
                n if n.starts_with(|c: char| c.is_ascii_digit() || c == '.') => constant(n.parse().ok()?),
                id => self.bindings.iter().find(|(k, _)| *k == id)?.1,
            }
        };
        while let Some(op) = self.rest.as_bytes().first().copied() {
            let prec = match op {
                b'+' | b'-' => 1,
                b'*' | b'/' => 2,
                _ => break,
            };
            if prec < min {
                break;
            }
            self.rest = self.rest[1..].trim_ascii_start();
            let y = self.expression(prec + 1, depth + 1)?;
            x = match op {
                b'+' => std::array::from_fn(|i| x[i] + y[i]),
                b'-' => std::array::from_fn(|i| x[i] - y[i]),
                b'/' if y[1..] == [0.; 4] && y[0] != 0. => x.map(|n| n / y[0]),
                b'*' => {
                    let mut acc = [0.; 5];
                    for (i, &a) in x.iter().enumerate() {
                        for (j, &b) in y.iter().enumerate() {
                            if a == 0. || b == 0. {
                                continue;
                            }
                            let k = match (i, j) {
                                (0, n) | (n, 0) => n,
                                (1, 2) | (2, 1) => 3,
                                _ => return None,
                            };
                            acc[k] += a * b;
                        }
                    }
                    acc
                }
                _ => return None,
            };
            if x.iter().any(|n| !n.is_finite() || n.abs() > 1e9) {
                return None;
            }
        }
        Some(x)
    }
}

pub(super) fn delta(s: &str, timing: [f64; 3]) -> Option<[f64; 2]> {
    if s.len() > 4096 || s.contains("++") || s.contains("--") {
        return None;
    }
    let mut parser = Parser { rest: s.trim_ascii(), bindings: vec![], budget: 96 };
    for (name, n) in ["inPoint", "outPoint", "startTime"].into_iter().zip(timing) {
        if n.is_finite() {
            parser.bindings.push((name, constant(n)))
        }
    }
    for _ in 0..10 {
        let before = parser.rest;
        let _ = parser.consume("var ") || parser.consume("const ") || parser.consume("let ");
        let Some(id) =
            parser.name().filter(|id| id.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && !id.contains('.') && parser.consume("="))
        else {
            parser.rest = before;
            break;
        };
        if matches!(id, "time" | "value" | "thisComp" | "thisLayer") || parser.bindings.iter().any(|(k, _)| *k == id) {
            return None;
        }
        let rhs = parser.expression(0, 0)?;
        if !parser.consume(";") {
            return None;
        }
        parser.bindings.push((id, rhs));
    }
    let result = parser.expression(0, 0)?;
    parser.consume(";");
    let derivative = [result[2], result[3]];
    (parser.rest.is_empty() && derivative != [0., 0.] && derivative.iter().all(|x| x.is_finite() && x.abs() <= 100_000.)).then_some(derivative)
}
#[test]
fn symbolic_rate_preserves_time_origin_and_rejects_unsupported_terms() {
    assert_eq!(delta("var v = @; value - (time - inPoint) * v / 2;", [3., 4., 0.]), Some([1.5, -0.5]));
    assert_eq!(delta("value + 10 * @ * time", [0.; 3]), Some([0., 10.]));
    for unsupported in ["@ * @", "time*time*@", "value*@", "@ / time", "1/@", "@+missing", "@;run()", "@-@", "time++*@"] {
        assert_eq!(delta(unsupported, [0.; 3]), None);
    }
}
