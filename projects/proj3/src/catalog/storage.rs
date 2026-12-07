use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, BufReader, BufWriter, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use serde::Serializer;

use crate::{is_id, log_remove_error, result::is_result_file_name};

use super::{Catalog, TableData, TableSnapshot};

const CATALOG_NAME: &str = "catalog.json";
const TEMP_CATALOG_NAME: &str = "catalog.json.tmp";
const IMPORT_SUFFIX: &str = ".isbd";

pub(super) struct TableDirectory {
    path: PathBuf,
    deleted: AtomicBool,
}

impl TableDirectory {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            path,
            deleted: AtomicBool::new(false),
        }
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn mark_deleted(&self) {
        self.deleted.store(true, Ordering::Relaxed);
    }
}

impl Drop for TableDirectory {
    fn drop(&mut self) {
        if self.deleted.load(Ordering::Relaxed) {
            log_remove_error(fs::remove_dir_all(&self.path), &self.path);
        }
    }
}

pub(crate) struct CatalogStorage {
    root: PathBuf,
    directory: File,
    _lock: File,
    write_error: Option<String>,
    #[cfg(test)]
    pub after_rename: Option<Box<dyn FnOnce() -> io::Result<()> + Send>>,
}

pub(crate) enum CatalogWriteError {
    BeforeRename(String),
    AfterRename(String),
}

impl CatalogWriteError {
    pub fn into_message(self) -> String {
        match self {
            Self::BeforeRename(message) | Self::AfterRename(message) => message,
        }
    }
}

impl CatalogStorage {
    /// Locks the database, restores its catalog, and removes files not referenced after recovery.
    pub fn open(root: &Path) -> Result<(Self, Catalog), String> {
        let root = fs::create_dir_all(root)
            .and_then(|()| fs::canonicalize(root))
            .map_err(|err| format!("Opening database directory {}: {err}", root.display()))?;
        let directory =
            File::open(&root).map_err(|err| format!("Opening catalog directory: {err}"))?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join("catalog.lock"))
            .map_err(|err| format!("Opening catalog lock: {err}"))?;
        lock.try_lock()
            .map_err(|err| format!("Locking database at {}: {err}", root.display()))?;

        let data: BTreeMap<String, TableData> = match File::open(root.join(CATALOG_NAME)) {
            Ok(file) => serde_json::from_reader(BufReader::new(file))
                .map_err(|err| format!("Reading catalog: {err}"))?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(err) => return Err(format!("Opening catalog: {err}")),
        };
        for (id, table) in &data {
            if !is_id(id) || table.files.iter().any(|name| !is_import_file_name(name)) {
                return Err("Invalid table ID or data file name in catalog".into());
            }
            if table.schema.columns.is_empty() {
                return Err(format!(
                    "Invalid schema for table {:?}: expected at least one column",
                    table.schema.name
                ));
            }
        }
        let tables_dir = root.join("tables");
        let tables = data
            .into_iter()
            .map(|(id, data)| {
                let table = TableSnapshot::new(tables_dir.join(&id), data);
                (id, table)
            })
            .collect();
        let storage = Self {
            root,
            directory,
            _lock: lock,
            write_error: None,
            #[cfg(test)]
            after_rename: None,
        };
        let catalog = Catalog { tables };
        for dir in [tables_dir, storage.results_dir()] {
            fs::create_dir_all(dir).map_err(|err| format!("Creating storage directory: {err}"))?;
        }
        // The catalog recovered at startup must be durable before its unreferenced
        // files can be removed, including after an interrupted catalog replacement.
        storage
            .directory
            .sync_all()
            .map_err(|err| format!("Syncing catalog directory: {err}"))?;
        storage
            .clean_storage(&catalog)
            .map_err(|err| format!("Cleaning storage: {err}"))?;
        Ok((storage, catalog))
    }

    pub fn results_dir(&self) -> PathBuf {
        self.root.join("results")
    }

    pub fn tables_dir(&self) -> PathBuf {
        self.root.join("tables")
    }

    pub fn ensure_writable(&self) -> Result<(), String> {
        match &self.write_error {
            Some(message) => Err(message.clone()),
            None => Ok(()),
        }
    }

    /// Publishes a synced catalog by rename; an error after rename leaves the commit outcome uncertain.
    pub fn persist(&mut self, catalog: &Catalog) -> Result<(), CatalogWriteError> {
        // Sync the replacement before rename and its directory after to publish
        // and persist a complete catalog.
        let temp = self.root.join(TEMP_CATALOG_NAME);
        let path = self.root.join(CATALOG_NAME);
        let before_rename =
            |err| CatalogWriteError::BeforeRename(format!("Writing catalog: {err}"));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(before_rename)?;
        let write = || -> io::Result<()> {
            let mut writer = BufWriter::new(file);
            serde_json::Serializer::new(&mut writer).collect_map(
                catalog
                    .tables
                    .iter()
                    .map(|(id, table)| (id, table.data.as_ref())),
            )?;
            writer.flush()?;
            writer.get_ref().sync_all()?;
            fs::rename(&temp, &path)
        };
        if let Err(err) = write() {
            log_remove_error(fs::remove_file(&temp), &temp);
            return Err(before_rename(err));
        }

        if let Err(err) = self.sync_catalog_directory() {
            // Either catalog version may survive a system crash. Keep the files
            // of both versions and stop writes until startup recovers the catalog.
            let message = format!(
                "Syncing catalog directory {}: {err}. Commit outcome is uncertain; reopen the database before writing",
                self.root.display()
            );
            self.write_error = Some(message.clone());
            return Err(CatalogWriteError::AfterRename(message));
        }
        Ok(())
    }

    fn sync_catalog_directory(&mut self) -> io::Result<()> {
        #[cfg(test)]
        if let Some(after_rename) = self.after_rename.take() {
            after_rename()?;
        }
        self.directory.sync_all()
    }

    fn clean_storage(&self, catalog: &Catalog) -> io::Result<()> {
        // Keep files referenced by the recovered catalog and remove abandoned imports and results.
        let temp = self.root.join(TEMP_CATALOG_NAME);
        log_remove_error(fs::remove_file(&temp), &temp);
        for dir in fs::read_dir(self.tables_dir())? {
            let dir = dir?;
            let name = dir.file_name();
            let Some(id) = name.to_str().filter(|name| is_id(name)) else {
                continue;
            };
            if !dir.file_type()?.is_dir() {
                continue;
            }
            if let Some(table) = catalog.get(id) {
                let listed: HashSet<_> = table.files().iter().map(String::as_str).collect();
                for file in fs::read_dir(dir.path())? {
                    let file = file?;
                    let name = file.file_name();
                    if let Some(name) = name.to_str() {
                        let is_import = is_import_file_name(name)
                            || name.strip_suffix(".tmp").is_some_and(is_import_file_name);
                        if is_import && !listed.contains(name) {
                            log_remove_error(fs::remove_file(file.path()), &file.path());
                        }
                    }
                }
            } else {
                log_remove_error(fs::remove_dir_all(dir.path()), &dir.path());
            }
        }
        for file in fs::read_dir(self.results_dir())? {
            let file = file?;
            if file.file_name().to_str().is_some_and(is_result_file_name) {
                log_remove_error(fs::remove_file(file.path()), &file.path());
            }
        }
        Ok(())
    }
}

pub(crate) fn import_file_name(query_id: &str, part: usize) -> String {
    format!("{query_id}-{part}{IMPORT_SUFFIX}")
}

fn is_import_file_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(IMPORT_SUFFIX) else {
        return false;
    };
    match stem.split_once('-') {
        Some((id, part)) => {
            is_id(id) && !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
        }
        None => is_id(stem),
    }
}
