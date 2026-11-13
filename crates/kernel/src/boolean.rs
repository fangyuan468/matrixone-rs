use crate::types::{Cell, Error, Result};

// MO accepts case-insensitive boolean names and numeric strings. Do not trim:
// the upstream parser passes the original string to strconv.ParseFloat.
fn text(value: &str) -> Result<bool> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "t" => Ok(true),
        "false" | "f" => Ok(false),
        _ => match value.parse::<f64>() {
            Ok(number) if number.is_finite() => Ok(number != 0.0),
            _ => Err(Error::new(
                20301,
                "HY000",
                format!("invalid input: '{value}' is not a valid bool expression"),
            )),
        },
    }
}

// At assignment the AST currently cannot distinguish an integer literal from
// a prepared integer parameter, and MO converts those differently.
pub(crate) fn assignment(value: Cell) -> Result<Cell> {
    match value {
        Cell::Int(value @ (0 | 1)) => Ok(Cell::Int(value)),
        Cell::Int(_) => Err(Error::unsupported(
            "BOOL integer assignment other than 0 or 1 requires parameter provenance",
        )),
        Cell::Float(value) if value.is_finite() => Ok(Cell::Int(i64::from(value != 0.0))),
        Cell::Text(value) => Ok(Cell::Int(i64::from(text(&value)?))),
        _ => Err(Error::unsupported(
            "BOOL assignment type is not implemented",
        )),
    }
}

pub(crate) fn comparison(value: Cell) -> Result<Cell> {
    match value {
        Cell::Null => Ok(Cell::Null),
        Cell::Int(value) => Ok(Cell::Int(i64::from(value != 0))),
        Cell::UInt(value) => Ok(Cell::Int(i64::from(value != 0))),
        Cell::Float(value) if value.is_finite() => Ok(Cell::Int(i64::from(value != 0.0))),
        Cell::Text(value) => Ok(Cell::Int(i64::from(text(&value)?))),
        _ => Err(Error::unsupported(
            "BOOL comparison type is not implemented",
        )),
    }
}
