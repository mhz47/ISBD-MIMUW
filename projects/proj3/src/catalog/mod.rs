use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::{Deserialize, Serialize};

mod storage;

#[cfg(all(test, unix))]
#[path = "../../tests/unit/catalog.rs"]
mod tests;

use self::storage::TableDirectory;
pub(crate) use self::storage::{import_file_name, CatalogStorage, CatalogWriteError};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TableSchema {
    pub name: String,
    pub columns: Vec<Column>,
}

impl TableSchema {
    pub(crate) fn column_indices(&self) -> HashMap<&str, usize> {
        self.columns
            .iter()
            .enumerate()
            .map(|(index, column)| (column.name.as_str(), index))
            .collect()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Column {
    pub name: String,
    #[serde(rename = "type")]
    pub column_type: LogicalColumnType,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub enum LogicalColumnType {
    #[serde(rename = "INT64")]
    Int64,
    #[serde(rename = "BOOLEAN")]
    Boolean,
    #[serde(rename = "VARCHAR")]
    Varchar,
}

#[derive(Clone, Deserialize, Serialize)]
struct TableData {
    schema: TableSchema,
    files: Vec<String>,
}

// Shared directory ownership keeps accepted scans' files alive after DELETE
// until their snapshots drop.
#[derive(Clone)]
pub(crate) struct TableSnapshot {
    data: Arc<TableData>,
    directory: Arc<TableDirectory>,
}

impl TableSnapshot {
    fn new(path: PathBuf, data: TableData) -> Self {
        Self {
            data: Arc::new(data),
            directory: Arc::new(TableDirectory::new(path)),
        }
    }

    pub fn schema(&self) -> &TableSchema {
        &self.data.schema
    }

    pub fn path(&self) -> &Path {
        self.directory.path()
    }

    pub fn files(&self) -> &[String] {
        &self.data.files
    }

    /// Defers directory removal until the last snapshot reference is dropped.
    pub fn mark_deleted(&self) {
        self.directory.mark_deleted();
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableSummary {
    table_id: String,
    name: String,
}

#[derive(Clone)]
pub(crate) struct Catalog {
    tables: BTreeMap<String, TableSnapshot>,
}

#[derive(Debug)]
pub enum CreateError {
    InvalidSchema(String),
    Storage(String),
}

impl Catalog {
    pub fn list(&self) -> Vec<TableSummary> {
        self.tables
            .iter()
            .map(|(id, table)| TableSummary {
                table_id: id.clone(),
                name: table.schema().name.clone(),
            })
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<&TableSnapshot> {
        self.tables.get(id)
    }

    pub fn find(&self, name: &str) -> Option<(&str, &TableSnapshot)> {
        self.tables
            .iter()
            .find(|(_, table)| table.schema().name == name)
            .map(|(id, table)| (id.as_str(), table))
    }

    pub fn create(
        &mut self,
        schema: TableSchema,
        tables_dir: &Path,
    ) -> Result<String, CreateError> {
        use CreateError::InvalidSchema;

        if schema.name.is_empty() {
            return Err(InvalidSchema("Table name must not be empty".into()));
        }
        if self.find(&schema.name).is_some() {
            return Err(InvalidSchema(format!(
                "Table {:?} already exists",
                schema.name
            )));
        }
        if schema.columns.is_empty() {
            return Err(InvalidSchema("Table must have at least one column".into()));
        }
        let mut names = HashSet::new();
        for column in &schema.columns {
            if !names.insert(column.name.as_str()) {
                return Err(InvalidSchema(format!(
                    "Duplicate column name {:?}",
                    column.name
                )));
            }
            // Stored schemas can also contain BOOLEAN from older catalogs.
            if !matches!(
                column.column_type,
                LogicalColumnType::Int64 | LogicalColumnType::Varchar
            ) {
                return Err(InvalidSchema(format!(
                    "Column {:?} must use type INT64 or VARCHAR",
                    column.name
                )));
            }
        }

        let id = new_id();
        if self.tables.contains_key(&id) {
            return Err(CreateError::Storage("Table ID collision".into()));
        }
        self.tables.insert(
            id.clone(),
            TableSnapshot::new(
                tables_dir.join(&id),
                TableData {
                    schema,
                    files: Vec::new(),
                },
            ),
        );
        Ok(id)
    }

    pub fn remove(&mut self, id: &str) -> Option<TableSnapshot> {
        self.tables.remove(id)
    }

    pub fn append(&self, id: &str, files: &[String]) -> Result<Option<Self>, String> {
        if !self.tables.contains_key(id) {
            return Err("Destination table was deleted".into());
        }
        if files.is_empty() {
            return Ok(None);
        }

        let mut next = self.clone();
        let table = next
            .tables
            .get_mut(id)
            .expect("table exists in cloned catalog");
        Arc::make_mut(&mut table.data)
            .files
            .extend_from_slice(files);
        Ok(Some(next))
    }
}

pub fn new_id() -> String {
    format!("{:032x}", rand::random::<u128>())
}
