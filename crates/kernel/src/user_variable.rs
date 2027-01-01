use crate::types::{Cell, Error, Kind, Result, bad};
use std::collections::BTreeMap;

#[derive(Clone)]
pub(crate) struct UserVariable {
    pub(crate) value: Cell,
    kind: Kind,
    timestamp_zone: Option<crate::time_zone::TimeZone>,
}

pub(crate) type UserVariables = BTreeMap<String, UserVariable>;

#[derive(Clone, Copy)]
pub(crate) struct UserVariableView<'a> {
    published: &'a UserVariables,
    staged: Option<&'a UserVariables>,
}

impl<'a> UserVariableView<'a> {
    pub(crate) fn new(published: &'a UserVariables) -> Self {
        Self {
            published,
            staged: None,
        }
    }

    pub(crate) fn with_staged(published: &'a UserVariables, staged: &'a UserVariables) -> Self {
        Self {
            published,
            staged: Some(staged),
        }
    }

    pub(crate) fn get(self, name: &str) -> Option<&'a UserVariable> {
        self.staged
            .and_then(|staged| staged.get(name))
            .or_else(|| self.published.get(name))
    }
}

impl UserVariable {
    pub(crate) fn new(value: Cell, kind: Kind, zone: &crate::time_zone::TimeZone) -> Self {
        let timestamp_zone = matches!(kind, Kind::Timestamp(_)).then(|| zone.clone());
        Self {
            value,
            kind,
            timestamp_zone,
        }
    }

    pub(crate) fn read(&self) -> Result<Cell> {
        let unsupported =
            || Error::unsupported("user variable reads for this type are not implemented");
        match (&self.value, &self.kind) {
            (Cell::Null, _) => Ok(Cell::Null),
            (Cell::Int(value), Kind::Bool) => Ok(Cell::Text(
                if *value == 0 { "false" } else { "true" }.into(),
            )),
            (Cell::Int(value), kind) if kind.is_integer() => Ok(Cell::Text(value.to_string())),
            (Cell::UInt(value), kind) if kind.is_integer() => Ok(Cell::Text(value.to_string())),
            (Cell::Decimal(value), Kind::Decimal(..)) => Ok(Cell::Text(value.clone())),
            (Cell::Text(value), kind) if kind.is_text() => Ok(Cell::Text(value.clone())),
            (Cell::Binary(value), kind) if kind.is_binary() => Ok(Cell::Binary(value.clone())),
            (Cell::Json(value), Kind::Json) => Ok(Cell::Text(value.clone())),
            (Cell::Date(value), Kind::Date) => Ok(Cell::Text(value.clone())),
            // MO's Time.String and Datetime.String use scale zero for variables.
            (Cell::Time(value), Kind::Time(_)) => Ok(Cell::Text(crate::time::format(*value, 0))),
            (Cell::DateTime(value), Kind::DateTime(_)) => Ok(Cell::Text(
                value
                    .get(..19)
                    .ok_or_else(|| bad("invalid user variable DATETIME"))?
                    .into(),
            )),
            (Cell::Timestamp(value), Kind::Timestamp(scale)) => {
                let zone = self
                    .timestamp_zone
                    .as_ref()
                    .ok_or_else(|| bad("missing user variable TIMESTAMP zone"))?;
                let value = crate::timestamp::display(value, zone)?;
                let length = 19 + if *scale == 0 { 0 } else { 1 + scale };
                Ok(Cell::Text(
                    value
                        .get(..length)
                        .ok_or_else(|| bad("invalid user variable TIMESTAMP"))?
                        .into(),
                ))
            }
            _ => Err(unsupported()),
        }
    }
}
