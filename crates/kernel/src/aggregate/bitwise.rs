use super::{boolean_expression, charge};
use crate::types::*;
use sqlparser::ast::{BinaryOperator, DuplicateTreatment, Expr};

#[derive(Clone, Copy)]
pub(crate) enum Bitwise {
    And,
    Or,
    Xor,
}

impl Bitwise {
    pub(crate) fn bind(
        self,
        name: &str,
        arg: &Expr,
        kind: &Kind,
        treatment: Option<DuplicateTreatment>,
    ) -> Result<Kind> {
        // Only AND and OR have dedicated keyword productions in pinned MO.
        if matches!(self, Self::Xor) && treatment.is_some() {
            return Err(bad("BIT_XOR does not accept ALL or DISTINCT"));
        }
        let result = if boolean_expression(arg) {
            Err("BOOL")
        } else if kind.is_integer() {
            Ok(Kind::Uint64)
        } else if matches!(kind, Kind::Binary)
            && crate::string_functions::binary_number(arg).is_some()
        {
            Err("VARCHAR")
        } else if matches!(
            kind,
            Kind::Binary | Kind::FixedBinary(_) | Kind::Varbinary(_)
        ) {
            Ok(kind.clone())
        } else {
            Err(match kind {
                Kind::Char(_) => "CHAR",
                Kind::Decimal(39.., _) => "DECIMAL256",
                Kind::Decimal(..) | Kind::Float => "DOUBLE",
                _ => crate::vector_ops::type_name(kind, arg),
            })
        }
        .map_err(|ty| {
            Error::new(
                20203,
                "HY000",
                format!("invalid argument aggregate function {name}, bad value [{ty}]"),
            )
        })?;
        if treatment == Some(DuplicateTreatment::Distinct) {
            return Err(Error::new(
                20101,
                "HY000",
                "internal error: distinct bit operations are not supported: ",
            ));
        }
        Ok(result)
    }

    pub(crate) fn add(self, slot: &mut Cell, value: Cell, bytes: &mut usize) -> Result<()> {
        let value = match value {
            Cell::Int(v) => Cell::UInt(v as u64),
            Cell::UInt(_) | Cell::Binary(_) => value,
            _ => return Err(bad("invalid bitwise aggregate value")),
        };
        match (&mut *slot, value) {
            (Cell::Null, first) => {
                charge(bytes, crate::types::row_cell_payload(&first))?;
                *slot = first;
            }
            (Cell::UInt(a), Cell::UInt(b)) => match self {
                Self::And => *a &= b,
                Self::Or => *a |= b,
                Self::Xor => *a ^= b,
            },
            (left @ Cell::Binary(_), right @ Cell::Binary(_)) => {
                let op = match self {
                    Self::And => BinaryOperator::BitwiseAnd,
                    Self::Or => BinaryOperator::BitwiseOr,
                    Self::Xor => BinaryOperator::BitwiseXor,
                };
                *left = crate::arithmetic::binary_bitwise(
                    std::mem::replace(left, Cell::Null),
                    right,
                    &op,
                )?;
            }
            _ => return Err(bad("inconsistent bitwise aggregate types")),
        }
        Ok(())
    }
}
