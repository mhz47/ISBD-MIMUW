use crate::catalog::{Catalog, TableSnapshot};

use super::SelectQuery;

pub(super) struct SelectPlan {
    pub(super) table: TableSnapshot,
}

impl SelectPlan {
    pub(super) fn new(query: &SelectQuery, catalog: &Catalog) -> Result<Self, String> {
        let name = &query.table_name;
        let (_, table) = catalog
            .find(name)
            .ok_or_else(|| format!("Unknown table {name:?}"))?;
        Ok(Self {
            table: table.clone(),
        })
    }
}
