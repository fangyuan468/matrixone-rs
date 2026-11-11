//! Isolated math probe. This is not connected to SQL binding or execution.
use std::io::{self, BufRead};

fn input(value: &str) -> Option<f64> {
    if value == "NULL" {
        None
    } else {
        Some(value.parse().expect("finite numeric input"))
    }
}

fn output(value: Option<f64>) -> String {
    match value {
        None => "NULL".into(),
        Some(v) if v.is_nan() => "NAN".into(),
        Some(v) if v == f64::INFINITY => "+INF".into(),
        Some(v) if v == f64::NEG_INFINITY => "-INF".into(),
        Some(v) => format!("{:016x}", v.to_bits()),
    }
}

fn main() {
    let use_libm = std::env::args().nth(1).as_deref() == Some("libm");
    for line in io::stdin().lock().lines() {
        let line = line.expect("read input");
        let fields: Vec<_> = line.split('\t').collect();
        let name = fields[0];
        let a = fields.get(1).and_then(|v| input(v));
        let b = fields.get(2).and_then(|v| input(v));
        let ln = |x: f64| if use_libm { libm::log(x) } else { x.ln() };
        let result = match (name, a, b) {
            ("pi", _, _) => Some(std::f64::consts::PI),
            ("ln", Some(x), _) if x > 0.0 => Some(ln(x)),
            ("log2", Some(x), _) if x > 0.0 => {
                Some(if use_libm { libm::log2(x) } else { x.log2() })
            }
            ("log10", Some(x), _) if x > 0.0 => {
                Some(if use_libm { libm::log10(x) } else { x.log10() })
            }
            ("log", Some(base), Some(x)) if base > 0.0 && base != 1.0 && x > 0.0 => {
                Some(ln(x) / ln(base))
            }
            ("exp", Some(x), _) => {
                let value = if use_libm { libm::exp(x) } else { x.exp() };
                if value.is_infinite() {
                    println!("OVERFLOW");
                    continue;
                }
                Some(value)
            }
            ("pow", Some(x), Some(y)) => Some(if use_libm { libm::pow(x, y) } else { x.powf(y) }),
            _ => None,
        };
        println!("{}", output(result));
    }
}
