use std::{env, io, path::PathBuf};

use isbd_server::{api, query::Engine};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let address = env::var("ISBD_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".into());
    let data_dir = env::var_os("ISBD_DATA_DIR").map_or_else(|| PathBuf::from("db"), PathBuf::from);
    let engine = Engine::open(data_dir).map_err(io::Error::other)?;
    let listener = tokio::net::TcpListener::bind(address).await?;
    eprintln!("ISBD server listening on {}", listener.local_addr()?);
    axum::serve(listener, api::router(engine)).await?;
    Ok(())
}
