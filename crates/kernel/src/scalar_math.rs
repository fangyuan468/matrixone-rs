//! Bounded scalar overloads used when composing FORMAT with numeric functions.
use crate::types::*;
use sqlparser::ast::{CeilFloorKind, DateTimeField, Expr};

pub(crate) fn supports(name: &str) -> bool {
    matches!(
        name,
        "sin"
            | "cos"
            | "tan"
            | "cot"
            | "atan"
            | "sinh"
            | "exp"
            | "power"
            | "pow"
            | "ceil"
            | "ceiling"
            | "floor"
            | "round"
    )
}

pub(crate) fn rounding_ast(field: &CeilFloorKind) -> Result<()> {
    if matches!(
        field,
        CeilFloorKind::DateTimeField(DateTimeField::NoDateTime)
    ) {
        Ok(())
    } else {
        Err(Error::unsupported(
            "rounding scale and datetime units are not implemented",
        ))
    }
}

pub(crate) fn validate(name: &str, values: &[&Expr], kinds: &[Kind]) -> Result<Kind> {
    let arity = if matches!(name, "power" | "pow") {
        2
    } else {
        1
    };
    if values.len() != arity {
        return Err(Error::unsupported(
            "scalar math argument count is not implemented",
        ));
    }
    for (expr, kind) in values.iter().zip(kinds) {
        if crate::arithmetic::boolean_literal(expr) {
            return Err(Error::unsupported(
                "BOOL scalar math conversion is not implemented",
            ));
        }
        if !crate::conditional::null_literal(expr)
            && !(kind.is_integer()
                || kind.is_text()
                || matches!(kind, Kind::Float | Kind::Float32 | Kind::Decimal(..)))
        {
            return Err(Error::unsupported(
                "scalar math input type is not implemented",
            ));
        }
    }
    if matches!(name, "ceil" | "ceiling" | "floor" | "round") {
        if crate::conditional::null_literal(values[0]) {
            // fixedTypeMatch chooses the first (UINT64) overload for untyped NULL.
            return Ok(Kind::Uint64);
        }
        let kind = &kinds[0];
        if matches!(kind, Kind::Decimal(..))
            || (!kind.is_text() && crate::arithmetic::implicit_decimal(values[0]))
        {
            return Err(Error::unsupported("DECIMAL rounding is not implemented"));
        }
        return Ok(
            if *kind == Kind::Uint64
                || matches!(
                    kind,
                    Kind::Uint8 | Kind::Uint16 | Kind::Uint24 | Kind::Uint32
                )
            {
                Kind::Uint64
            } else if kind.is_integer() || (kind.is_text() && !matches!(name, "ceil" | "ceiling")) {
                Kind::Int
            } else {
                Kind::Float
            },
        );
    }
    Ok(Kind::Float)
}

// MO CeilStr calls ParseFloat directly, whereas ordinary numeric CAST maps
// malformed float text to zero. Do not conflate the two conversion contracts.
fn ceil_text(text: &str) -> Result<Cell> {
    if text.contains('_')
        || text.trim_start_matches(['+', '-']).starts_with("0x")
        || text.trim_start_matches(['+', '-']).starts_with("0X")
    {
        return Err(Error::unsupported(
            "hexadecimal or separated CEIL text is not implemented",
        ));
    }
    let error = |reason| {
        Error::new(
            20101,
            "HY000",
            format!("strconv.ParseFloat: parsing {text:?}: {reason}"),
        )
    };
    let number = text.parse::<f64>().map_err(|_| error("invalid syntax"))?;
    if !number.is_finite() {
        if text.bytes().any(|b| b.is_ascii_digit()) {
            return Err(error("value out of range"));
        }
        return Err(Error::unsupported(
            "non-finite scalar math is not implemented",
        ));
    }
    Ok(Cell::Float(number))
}

pub(crate) fn evaluate(name: &str, values: Vec<Cell>, kind: &Kind) -> Result<Cell> {
    if values.contains(&Cell::Null) {
        return Ok(Cell::Null);
    }
    let mut values = values.into_iter();
    let value = values
        .next()
        .ok_or_else(|| bad("missing scalar math argument"))?;
    if matches!(name, "ceil" | "ceiling" | "floor" | "round") && kind.is_integer() {
        // Integer rounding with the default scale is exact, including UINT64_MAX.
        return crate::numeric_cast::cast(value, kind);
    }
    let value = if matches!(name, "ceil" | "ceiling") {
        match value {
            Cell::Text(text) => ceil_text(&text)?,
            value => crate::numeric_cast::cast(value, &Kind::Float)?,
        }
    } else {
        crate::numeric_cast::cast(value, &Kind::Float)?
    };
    let Cell::Float(x) = value else {
        unreachable!()
    };
    let result = match name {
        "sin" => x.sin(),
        "cos" => x.cos(),
        "tan" => x.tan(),
        "cot" if x == 0.0 => {
            return Err(Error::new(
                20203,
                "HY000",
                "invalid argument cot, bad value 0",
            ));
        }
        // Preserve momath.Cot's formula, including its floating point rounding.
        "cot" => (std::f64::consts::FRAC_PI_2 - x).tan(),
        "atan" => x.atan(),
        "sinh" => x.sinh(),
        "exp" => x.exp(),
        "power" | "pow" => {
            let Cell::Float(y) = crate::numeric_cast::cast(
                values.next().ok_or_else(|| bad("missing power exponent"))?,
                &Kind::Float,
            )?
            else {
                unreachable!()
            };
            x.powf(y)
        }
        "ceil" | "ceiling" => x.ceil(),
        "floor" => x.floor(),
        // MO RoundFloat64 uses math.RoundToEven, not half-away-from-zero.
        "round" => x.round_ties_even(),
        _ => {
            return Err(Error::unsupported(
                "scalar math function is not implemented",
            ));
        }
    };
    if !result.is_finite() {
        return Err(Error::new(
            1690,
            "22001",
            format!("data out of range: scalar {name}"),
        ));
    }
    Ok(Cell::Float(result))
}
