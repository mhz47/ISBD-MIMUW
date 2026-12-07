use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
};

use tokio::sync::{Mutex as AsyncMutex, Semaphore};

use crate::{
    catalog::{
        new_id, Catalog, CatalogStorage, CatalogWriteError, CreateError, TableSchema, TableSummary,
    },
    copy::{CopyPlan, StagedImport},
    result::{result_path, ResultFile},
    scan::scan_table,
};

mod model;
mod select_plan;

pub use self::model::{CopyQuery, QueryDefinition, QueryInfo, QuerySummary, SelectQuery};
use self::{model::QueryStatus, select_plan::SelectPlan};

// Limit overlapping scan/import memory peaks by bounding concurrent work.
const QUERY_WORKERS: usize = 4;

#[cfg(test)]
#[path = "../../tests/unit/query.rs"]
mod tests;

enum QueryState {
    Created,
    Planning,
    Running,
    Completed(Option<Arc<ResultFile>>),
    Failed(String),
}

impl QueryState {
    fn status(&self) -> QueryStatus {
        match self {
            Self::Created => QueryStatus::Created,
            Self::Planning => QueryStatus::Planning,
            Self::Running => QueryStatus::Running,
            Self::Completed(_) => QueryStatus::Completed,
            Self::Failed(_) => QueryStatus::Failed,
        }
    }
}

struct Query {
    definition: QueryDefinition,
    state: QueryState,
}

enum QueryTask {
    Copy { table_id: String, plan: CopyPlan },
    Select(SelectPlan),
}

impl Query {
    fn summary(&self, id: &str) -> QuerySummary {
        QuerySummary {
            query_id: id.to_owned(),
            status: self.state.status(),
        }
    }
}

#[derive(Debug)]
pub enum SubmitError {
    InvalidQuery(String),
    IdCollision,
}

#[derive(Debug)]
pub enum QueryAccessError {
    NotFound,
    Unavailable,
}

struct State {
    catalog: Arc<Catalog>,
    queries: HashMap<String, Query>,
}

impl State {
    fn set_state(&mut self, id: &str, state: QueryState) {
        self.queries
            .get_mut(id)
            .expect("accepted query remains registered")
            .state = state;
    }
}

#[derive(Clone)]
pub struct Engine {
    state: Arc<Mutex<State>>,
    storage: Arc<AsyncMutex<CatalogStorage>>,
    results_dir: PathBuf,
    workers: Arc<Semaphore>,
}

impl Engine {
    /// Opens the database, acquires its process lock, and restores the persisted catalog.
    pub fn open(root: PathBuf) -> Result<Self, String> {
        let (storage, catalog) = CatalogStorage::open(&root)?;
        let results_dir = storage.results_dir();
        let workers = Arc::new(Semaphore::new(QUERY_WORKERS));
        Ok(Self {
            state: Arc::new(Mutex::new(State {
                catalog: Arc::new(catalog),
                queries: HashMap::new(),
            })),
            storage: Arc::new(AsyncMutex::new(storage)),
            results_dir,
            workers,
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("database state lock")
    }

    fn catalog(&self) -> Arc<Catalog> {
        self.lock().catalog.clone()
    }

    fn set_query_state(&self, id: &str, state: QueryState) {
        self.lock().set_state(id, state);
    }

    async fn write_catalog<T: Send + 'static>(
        &self,
        update: impl FnOnce(&Self, &mut CatalogStorage) -> T + Send + 'static,
    ) -> Result<T, String> {
        // Writers queue asynchronously. Disk I/O never takes the lock used by readers.
        let mut storage = self.storage.clone().lock_owned().await;
        let engine = self.clone();
        tokio::task::spawn_blocking(move || {
            storage.ensure_writable()?;
            Ok(update(&engine, &mut storage))
        })
        .await
        .map_err(|err| format!("Catalog writer failed: {err}"))?
    }

    fn publish_catalog(&self, catalog: Catalog, copy_id: Option<&str>) {
        let previous = {
            let mut state = self.lock();
            let previous = std::mem::replace(&mut state.catalog, Arc::new(catalog));
            if let Some(id) = copy_id {
                state.set_state(id, QueryState::Completed(None));
            }
            previous
        };
        drop(previous);
    }

    pub fn tables(&self) -> Vec<TableSummary> {
        self.catalog().list()
    }

    pub fn table(&self, id: &str) -> Option<TableSchema> {
        self.catalog().get(id).map(|table| table.schema().clone())
    }

    pub async fn create_table(&self, schema: TableSchema) -> Result<String, CreateError> {
        self.write_catalog(move |engine, storage| {
            let mut catalog = engine.catalog().as_ref().clone();
            let id = catalog.create(schema, &storage.tables_dir())?;
            storage
                .persist(&catalog)
                .map_err(|err| CreateError::Storage(err.into_message()))?;
            engine.publish_catalog(catalog, None);
            Ok(id)
        })
        .await
        .map_err(CreateError::Storage)?
    }

    /// Removes a table from the catalog; active snapshots keep its files until they are dropped.
    pub async fn delete_table(&self, id: &str) -> Result<bool, String> {
        let id = id.to_owned();
        self.write_catalog(move |engine, storage| {
            let mut catalog = engine.catalog().as_ref().clone();
            let Some(removed) = catalog.remove(&id) else {
                return Ok(false);
            };
            storage
                .persist(&catalog)
                .map_err(CatalogWriteError::into_message)?;
            engine.publish_catalog(catalog, None);
            removed.mark_deleted();
            Ok(true)
        })
        .await?
    }

    pub fn queries(&self) -> Vec<QuerySummary> {
        self.lock()
            .queries
            .iter()
            .map(|(id, query)| query.summary(id))
            .collect()
    }

    pub fn query(&self, id: &str) -> Option<QueryInfo> {
        let state = self.lock();
        let query = state.queries.get(id)?;
        Some(QueryInfo {
            summary: query.summary(id),
            query_definition: query.definition.clone(),
            is_result_available: matches!(&query.state, QueryState::Completed(Some(_))),
        })
    }

    pub fn error(&self, id: &str) -> Result<String, QueryAccessError> {
        let state = self.lock();
        let query = state.queries.get(id).ok_or(QueryAccessError::NotFound)?;
        match &query.state {
            QueryState::Failed(reason) => Ok(reason.clone()),
            _ => Err(QueryAccessError::Unavailable),
        }
    }

    /// Returns a completed result without removing it from the query registry.
    pub fn get_result(&self, id: &str) -> Result<Arc<ResultFile>, QueryAccessError> {
        self.access_result(id, |result| result.clone())
    }

    /// Removes a completed result from the registry while keeping it alive for existing readers.
    pub fn take_result(&self, id: &str) -> Result<Arc<ResultFile>, QueryAccessError> {
        self.access_result(id, Option::take)
    }

    fn access_result(
        &self,
        id: &str,
        access: impl FnOnce(&mut Option<Arc<ResultFile>>) -> Option<Arc<ResultFile>>,
    ) -> Result<Arc<ResultFile>, QueryAccessError> {
        let mut state = self.lock();
        let query = state
            .queries
            .get_mut(id)
            .ok_or(QueryAccessError::NotFound)?;
        match &mut query.state {
            QueryState::Completed(result) => access(result).ok_or(QueryAccessError::Unavailable),
            _ => Err(QueryAccessError::Unavailable),
        }
    }

    /// Binds the query to the current catalog and schedules execution, returning its ID immediately.
    pub fn submit(&self, definition: QueryDefinition) -> Result<String, SubmitError> {
        use SubmitError::InvalidQuery;

        let id = new_id();
        let task = {
            let mut state = self.lock();
            // Bind the snapshot and register the query under the same state lock.
            let task = match &definition {
                QueryDefinition::Copy(query) => {
                    let name = &query.destination_table_name;
                    let (table_id, table) = state
                        .catalog
                        .find(name)
                        .ok_or_else(|| InvalidQuery(format!("Unknown table {name:?}")))?;
                    let plan = CopyPlan::new(
                        table.clone(),
                        PathBuf::from(&query.source_filepath),
                        query.does_csv_contain_header.unwrap_or_default(),
                        query.destination_columns.as_deref(),
                    )
                    .map_err(InvalidQuery)?;
                    QueryTask::Copy {
                        table_id: table_id.to_owned(),
                        plan,
                    }
                }
                QueryDefinition::Select(query) => {
                    QueryTask::Select(SelectPlan::new(query, &state.catalog).map_err(InvalidQuery)?)
                }
            };
            if state.queries.contains_key(&id) {
                return Err(SubmitError::IdCollision);
            }
            state.queries.insert(
                id.clone(),
                Query {
                    definition,
                    state: QueryState::Created,
                },
            );
            task
        };
        let engine = self.clone();
        let query_id = id.clone();
        tokio::spawn(async move {
            if let Err(reason) = engine.run(&query_id, task).await {
                engine.set_query_state(&query_id, QueryState::Failed(reason));
            }
        });
        Ok(id)
    }

    async fn run(&self, id: &str, task: QueryTask) -> Result<(), String> {
        match task {
            QueryTask::Copy { table_id, plan } => self.run_copy(id, table_id, plan).await,
            QueryTask::Select(plan) => {
                self.set_query_state(id, QueryState::Planning);
                let permit = self
                    .workers
                    .clone()
                    .acquire_owned()
                    .await
                    .expect("query worker semaphore");
                self.set_query_state(id, QueryState::Running);
                let path = result_path(&self.results_dir, id);
                // Hold the worker slot until the blocking scan and result write finish.
                let result = tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    ResultFile::write(scan_table(&plan.table), path)
                })
                .await
                .map_err(|err| format!("Query worker failed: {err}"))??;
                self.set_query_state(id, QueryState::Completed(Some(Arc::new(result))));
                Ok(())
            }
        }
    }

    async fn run_copy(&self, id: &str, table_id: String, plan: CopyPlan) -> Result<(), String> {
        // Keep the COPY slot through publication so staged files stay bounded.
        let _permit = self
            .workers
            .acquire()
            .await
            .expect("query worker semaphore");
        let query_id = id.to_owned();
        let engine = self.clone();
        let import = tokio::task::spawn_blocking(move || {
            engine.set_query_state(&query_id, QueryState::Running);
            plan.execute(&query_id)
        })
        .await
        .map_err(|err| format!("COPY worker failed: {err}"))??;
        self.finish_copy(id.to_owned(), table_id, import).await
    }

    async fn finish_copy(
        &self,
        id: String,
        table_id: String,
        mut import: StagedImport,
    ) -> Result<(), String> {
        self.write_catalog(move |engine, storage| {
            let Some(catalog) = engine.catalog().append(&table_id, import.file_names())? else {
                engine.set_query_state(&id, QueryState::Completed(None));
                return Ok(());
            };
            let commit = storage.persist(&catalog);
            // After rename, the catalog may reference these files even if sync failed.
            if !matches!(&commit, Err(CatalogWriteError::BeforeRename(_))) {
                import.retain_files();
            }
            commit.map_err(CatalogWriteError::into_message)?;
            engine.publish_catalog(catalog, Some(&id));
            Ok(())
        })
        .await?
    }
}
