use std::{io, path::Path};

pub mod api;
pub mod catalog;
mod copy;
mod json;
pub mod query;
mod result;
mod scan;

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod test_support;

fn is_id(name: &str) -> bool {
    name.len() == 32 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn log_remove_error(result: io::Result<()>, path: &Path) {
    if let Err(err) = result {
        if err.kind() != io::ErrorKind::NotFound {
            eprintln!("Removing {}: {err}", path.display());
        }
    }
}
