use crate::{decimal::FixedDecimal, types::*};

#[derive(Clone, Copy)]
pub(super) enum Statistic {
    Variance,
    SampleVariance,
    StdDev,
    SampleStdDev,
}

impl Statistic {
    pub(super) fn named(name: &str) -> Option<Self> {
        Some(match name {
            "var_pop" | "variance" => Self::Variance,
            "var_samp" => Self::SampleVariance,
            "std" | "stddev" | "stddev_pop" => Self::StdDev,
            "stddev_samp" => Self::SampleStdDev,
            _ => return None,
        })
    }

    fn sample(self) -> bool {
        matches!(self, Self::SampleVariance | Self::SampleStdDev)
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Moments {
    count: u64,
    sum: f64,
    squares: f64,
}

impl Moments {
    pub(super) fn add(&mut self, value: Cell) -> Result<()> {
        let value = match value {
            Cell::Int(v) => v as f64,
            Cell::UInt(v) => v as f64,
            Cell::Float(v) => v,
            Cell::Decimal(v) => decimal_input(
                FixedDecimal::parse(&v).ok_or_else(|| bad("invalid DECIMAL aggregate input"))?,
            ),
            _ => return Err(bad("invalid statistical aggregate input")),
        };
        self.count += 1;
        self.sum += value;
        // The fixed MO arm64 artifact fuses the multiply and add in both fill paths.
        self.squares = value.mul_add(value, self.squares);
        Ok(())
    }

    pub(super) fn finish(self, statistic: Statistic, input: &Kind) -> Result<Cell> {
        if self.count == 0 || (self.count == 1 && statistic.sample()) {
            return Ok(Cell::Null);
        }
        let mut result = 0.0;
        if self.count > 1 {
            let count = self.count as f64;
            let mean = self.sum / count;
            let (part1, part2, raw) = if statistic.sample() {
                let denominator = (self.count - 1) as f64;
                let part1 = self.squares / denominator;
                let part2 = mean * mean * count / denominator;
                (part1, part2, part1 - part2)
            } else {
                let part1 = self.squares / count;
                (part1, mean * mean, (-mean).mul_add(mean, part1))
            };
            result = raw;
            let magnitude = part1.abs().max(part2.abs());
            let ulp = magnitude.next_up() - magnitude;
            // MO suppresses cancellation noise up to eight units in the last place.
            if magnitude > 0.0 && ulp.is_finite() && result.abs() <= 8.0 * ulp {
                result = 0.0;
            }
        }
        if matches!(statistic, Statistic::StdDev | Statistic::SampleStdDev) {
            result = result.sqrt();
        }
        match super::decimal_avg_result(input) {
            Kind::Decimal(_, scale) => decimal_result(result, scale),
            _ => Ok(Cell::Float(result)),
        }
    }
}

const TWO_TO_64: f64 = 18_446_744_073_709_551_616.0;
const TEN_TO_19: f64 = 1e19;

fn decimal_input(value: FixedDecimal) -> f64 {
    let coefficient = value.coefficient.unsigned_abs();
    let mut scaled = ((coefficient >> 64) as f64).mul_add(TWO_TO_64, (coefficient as u64) as f64);
    let mut scale = value.scale;
    while scale > 19 {
        scaled /= TEN_TO_19;
        scale -= 19;
    }
    scaled /= 10u64.pow(scale as u32) as f64;
    if value.coefficient < 0 {
        -scaled
    } else {
        scaled
    }
}

fn decimal_result(value: f64, mut scale: usize) -> Result<Cell> {
    let output_scale = scale;
    let error = || {
        Error::new(
            20301,
            "HY000",
            format!(
                "invalid input: Can't convert Float64 To Decimal128: {value:.6}(38,{output_scale})"
            ),
        )
    };
    let mut scaled = value.abs();
    if !scaled.is_finite() {
        return Err(error());
    }
    while scale > 19 {
        scaled *= TEN_TO_19;
        scale -= 19;
    }
    scaled *= 10u64.pow(scale as u32) as f64;
    if !scaled.is_finite() {
        return Err(error());
    }
    let mut dropped = 0;
    while scaled > TWO_TO_64 {
        scaled /= 10.0;
        dropped += 1;
    }
    let coefficient = if dropped != 0 {
        let max_dropped = if scaled < TEN_TO_19 { 19 } else { 18 };
        if dropped > max_dropped {
            return Err(error());
        }
        scaled as u128 * 10u128.pow(dropped)
    } else if scaled * 2.0 <= TWO_TO_64 && ((scaled * 2.0) as u128) & 1 == 1 {
        scaled as u128 + 1
    } else {
        scaled as u128
    };
    let coefficient = coefficient as i128;
    Ok(FixedDecimal {
        coefficient: if value < 0.0 {
            -coefficient
        } else {
            coefficient
        },
        scale: output_scale,
    }
    .into_cell())
}
