//! Checked non-recursive CTE metadata retained for statement execution.
use crate::types::Schema;
use sqlparser::ast::Query;

// D1 retains this statement-local result for the next planning stage. The
// schemas come from the original checks in the same view when the input is
// identical, or from binding the actual parameters after all checks.
#[allow(dead_code)]
pub(crate) struct CheckedReadSelectCtes {
    pub(crate) parsed: crate::sql::ReadSelectCtes,
    pub(crate) schemas: Vec<Schema>,
}

impl CheckedReadSelectCtes {
    #[allow(dead_code)]
    pub(crate) fn input(&self, id: crate::sql::CteId) -> Option<(&Query, &Schema)> {
        let declaration = self.parsed.declarations.get(id.ordinal)?;
        let schema = self.schemas.get(id.ordinal)?;
        (declaration.id == id).then_some((&declaration.input, schema))
    }
}
