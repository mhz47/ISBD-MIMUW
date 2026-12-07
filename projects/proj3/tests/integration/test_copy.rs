use std::fs;

#[cfg(target_os = "linux")]
use std::{
    io::{BufWriter, Write},
    path::PathBuf,
};

use axum::http::StatusCode;
use isbd_dbms::format::{BatchIterator, ColumnBatch, PAGE_SIZE};
use isbd_server::catalog::{Column, LogicalColumnType, TableSchema};
#[cfg(target_os = "linux")]
use isbd_server::query::Engine;
use serde_json::json;

#[cfg(target_os = "linux")]
use super::fixtures::{query_info, runtime};
use super::{
    fixtures::{
        assert_query_rejected, completed, copy, get_json, result, run_query, schema, select,
        submit_json,
    },
    test_support::TestDir,
};

#[tokio::test(flavor = "current_thread")]
async fn copy_skips_trailing_csv_columns_and_stores_the_mapped_values() {
    let dir = TestDir::new();
    let engine = dir.db();
    engine.create_table(schema()).await.unwrap();
    let source = dir.0.join("people.csv");
    fs::write(
        &source,
        "name,id,comment,extra\r\nAla,42,\"ignored, with\r\na newline\",also ignored\r\n",
    )
    .unwrap();

    let definition = json!({
        "sourceFilepath": source,
        "destinationTableName": "people",
        "doesCsvContainHeader": true,
        "destinationColumns": ["name", "id"],
    });
    let import = submit_json(&engine, definition.clone()).await;
    assert_eq!(completed(&engine, &import).await, "COMPLETED");
    let (status, submitted) = get_json(&engine, &format!("/query/{import}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(submitted["queryDefinition"], definition);

    let query = run_query(&engine, select()).await;
    assert_eq!(
        result(&engine, &query, None, true).await,
        json!([{"rowCount": 1, "columns": [[42], ["Ala"]]}])
    );
}

#[tokio::test(flavor = "current_thread")]
async fn copy_rejects_invalid_mappings_before_registration() {
    let dir = TestDir::new();
    let engine = dir.db();
    engine.create_table(schema()).await.unwrap();
    let source = dir.0.join("missing.csv");

    for (mapping, problem) in [
        (
            json!(["id", "unknown"]),
            "Unknown destination column \"unknown\"",
        ),
        (json!(["id", "id"]), "Duplicate destination column \"id\""),
        (json!(["id"]), "missing \"name\""),
    ] {
        let definition = json!({
            "sourceFilepath": source,
            "destinationTableName": "people",
            "destinationColumns": mapping,
        });
        assert_query_rejected(&engine, definition, problem).await;
    }
    assert_eq!(
        get_json(&engine, "/queries", None).await,
        (StatusCode::OK, json!([]))
    );
}

#[cfg(target_os = "linux")]
#[test]
fn copy_streams_a_large_ignored_field_under_a_memory_limit() {
    use std::{process::Command, time::Duration};
    use tokio::time::{sleep, timeout};

    const CHILD_SOURCE: &str = "ISBD_TEST_LARGE_IGNORED_CSV";
    const MIB: usize = 1024 * 1024;

    if let Some(source) = std::env::var_os(CHILD_SOURCE) {
        for (resource, limit) in [(libc::RLIMIT_AS, 128 * MIB), (libc::RLIMIT_CORE, 0)] {
            let limit = libc::rlimit {
                rlim_cur: limit as libc::rlim_t,
                rlim_max: limit as libc::rlim_t,
            };
            // SAFETY: setrlimit reads the initialized limit for this test process.
            let status = unsafe { libc::setrlimit(resource, &limit) };
            assert_eq!(status, 0, "{}", std::io::Error::last_os_error());
        }

        let source = PathBuf::from(source);
        runtime().block_on(async {
            let engine = Engine::open(source.with_file_name("db")).unwrap();
            engine.create_table(schema()).await.unwrap();
            let definition = serde_json::from_value(json!({
                "sourceFilepath": source,
                "destinationTableName": "people",
                "doesCsvContainHeader": true,
                "destinationColumns": ["id", "name"],
            }))
            .unwrap();
            let import = engine.submit(definition).unwrap();
            let status = timeout(Duration::from_secs(30), async {
                loop {
                    let query = query_info(&engine, &import);
                    let status = query["status"].as_str().unwrap();
                    if matches!(status, "COMPLETED" | "FAILED") {
                        break status.to_owned();
                    }
                    sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .expect("COPY did not finish");
            assert_eq!(status, "COMPLETED", "{:?}", engine.error(&import));
            let query = run_query(&engine, select()).await;
            assert_eq!(
                result(&engine, &query, None, true).await,
                json!([{"rowCount": 1, "columns": [[42], ["Ala"]]}])
            );
        });
        return;
    }

    let dir = TestDir::new();
    let source = dir.0.join("people.csv");
    let mut file = BufWriter::new(fs::File::create(&source).unwrap());
    let chunk = [b'x'; 64 * 1024];
    for (prefix, suffix) in [
        ("\"header ", "🙂\",name,comment,extra\r\n"),
        (
            "42,Ala,\"ignored, with \"\"quotes\"\" and\r\na newline ",
            "🙂\",ignored\r\n",
        ),
    ] {
        file.write_all(prefix.as_bytes()).unwrap();
        for _ in 0..(144 * MIB / chunk.len()) {
            file.write_all(&chunk).unwrap();
        }
        file.write_all(suffix.as_bytes()).unwrap();
    }
    file.flush().unwrap();
    drop(file);

    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "test_copy::copy_streams_a_large_ignored_field_under_a_memory_limit",
            "--test-threads=1",
        ])
        .env(CHILD_SOURCE, &source)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "limited COPY failed with {}\n{}\n{}",
        output.status,
        stdout,
        String::from_utf8_lossy(&output.stderr),
    );
}

#[tokio::test(flavor = "current_thread")]
async fn copy_preserves_empty_records_in_single_column_csv() {
    let dir = TestDir::new();
    let engine = dir.db();
    engine
        .create_table(TableSchema {
            name: "people".into(),
            columns: vec![Column {
                name: "name".into(),
                column_type: LogicalColumnType::Varchar,
            }],
        })
        .await
        .unwrap();

    for (file, input, has_header) in [
        ("header.csv", "name\r\n\r\nJan\r\n\r\n", true),
        ("headless.csv", "\nAla\n\n", false),
    ] {
        let path = dir.0.join(file);
        fs::write(&path, input).unwrap();
        let definition = serde_json::from_value(json!({
            "sourceFilepath": path,
            "destinationTableName": "people",
            "doesCsvContainHeader": has_header,
        }))
        .unwrap();
        run_query(&engine, definition).await;
    }

    let query = run_query(&engine, select()).await;
    let rows = result(&engine, &query, None, true).await;
    assert_eq!(rows[0]["rowCount"], 6);
    let mut names = rows[0]["columns"][0]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect::<Vec<_>>();
    names.sort_unstable();
    assert_eq!(names, ["", "", "", "", "Ala", "Jan"]);
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn copy_rejects_a_device_and_accepts_a_link_to_a_regular_file() {
    use std::os::unix::fs::symlink;

    let dir = TestDir::new();
    let engine = dir.db();
    let table_id = engine.create_table(schema()).await.unwrap();
    let device_link = dir.0.join("device.csv");
    symlink("/dev/null", &device_link).unwrap();

    let invalid = engine.submit(copy(&device_link, false)).unwrap();
    assert_eq!(completed(&engine, &invalid).await, "FAILED");
    let (status, error) = get_json(&engine, &format!("/error/{invalid}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(error["problems"][0]["error"]
        .as_str()
        .unwrap()
        .contains("not a regular file"));
    assert!(!dir.table_path(&table_id).exists());

    let input = dir.0.join("people.csv");
    let input_link = dir.0.join("input.csv");
    fs::write(&input, "1,Jan\n").unwrap();
    symlink(&input, &input_link).unwrap();

    run_query(&engine, copy(&input_link, false)).await;
    let query = run_query(&engine, select()).await;
    assert_eq!(
        result(&engine, &query, None, true).await,
        json!([{"rowCount": 1, "columns": [[1], ["Jan"]]}])
    );
}

#[tokio::test(flavor = "current_thread")]
async fn copy_splits_wide_rows_and_preserves_a_row_larger_than_the_batch_target() {
    let dir = TestDir::new();
    let source = dir.0.join("people.csv");
    let medium = "ą".repeat(1024 * 1024 + 1);
    let large = "b".repeat(4 * 1024 * 1024 + 1);
    let names = [medium.as_str(), &medium, &large, "Ala", "Ola"];
    let mut writer = BufWriter::new(fs::File::create(&source).unwrap());
    for (id, name) in names.iter().enumerate() {
        writeln!(writer, "{id},{name}").unwrap();
    }
    writer.flush().unwrap();
    drop(writer);

    let engine = dir.db();
    let table_id = engine.create_table(schema()).await.unwrap();
    run_query(&engine, copy(&source, false)).await;

    let directory = dir.table_path(&table_id);
    let files = fs::read_dir(directory)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(files.len(), 1);
    let path = files[0].path();
    let mut seen = 0;
    let mut batch_sizes = Vec::new();
    for batch in BatchIterator::new(path).unwrap() {
        let batch = batch.unwrap();
        let [ColumnBatch::Int64(ids), ColumnBatch::Varchar(values)] = batch.columns.as_slice()
        else {
            panic!("expected INT64 and VARCHAR columns");
        };
        batch_sizes.push(batch.num_rows);
        for (&id, value) in ids.values.iter().zip(values.values.iter()) {
            assert_eq!(id, seen as i64);
            assert_eq!(value, names[seen]);
            seen += 1;
        }
    }
    assert_eq!(batch_sizes, [1, 1, 1, 2]);
    assert_eq!(seen, names.len());
}

#[tokio::test(flavor = "current_thread")]
async fn copy_reports_csv_errors_after_submission() {
    let dir = TestDir::new();
    let engine = dir.db();
    engine.create_table(schema()).await.unwrap();
    let source = dir.0.join("people.csv");
    let definition = json!({
        "sourceFilepath": source,
        "destinationTableName": "people",
        "doesCsvContainHeader": true,
        "destinationColumns": ["id", "name"],
    });
    let missing = submit_json(&engine, definition.clone()).await;
    assert_eq!(completed(&engine, &missing).await, "FAILED");
    assert!(engine.error(&missing).unwrap().starts_with("Opening CSV"));

    for line_ending in ["\r\n", "\r"] {
        let prefix = format!(
            "id,name,comment{line_ending}1,Ala,\"ignored{line_ending}continuation\"{line_ending}"
        );
        for (row, error) in [
            ("bad,Jan,ignored", "expected INT64"),
            ("2,Jan", "has 2 columns, expected 3"),
        ] {
            fs::write(&source, format!("{prefix}{row}{line_ending}")).unwrap();
            let import = submit_json(&engine, definition.clone()).await;
            assert_eq!(completed(&engine, &import).await, "FAILED");
            let (status, body) = get_json(&engine, &format!("/error/{import}"), None).await;
            assert_eq!(status, StatusCode::OK);
            assert!(
                body["problems"][0]["error"]
                    .as_str()
                    .unwrap()
                    .contains(error),
                "line ending {line_ending:?}, row {row:?}, error {body}",
            );
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn copy_rolls_back_after_a_type_error_in_a_later_batch() {
    let dir = TestDir::new();
    let source = dir.csv("people.csv", "42,Jan\r\n");
    let engine = dir.db();
    let table_id = engine.create_table(schema()).await.unwrap();
    run_query(&engine, copy(&source, false)).await;

    let invalid = dir.0.join("invalid.csv");
    let mut input = "0,Ala\r\n".repeat(PAGE_SIZE);
    input.push_str("bad,Jan\r\n");
    fs::write(&invalid, input).unwrap();
    let query = engine.submit(copy(&invalid, false)).unwrap();
    assert_eq!(completed(&engine, &query).await, "FAILED");
    assert!(engine.error(&query).unwrap().contains("expected INT64"));
    assert_eq!(fs::read_dir(dir.table_path(&table_id)).unwrap().count(), 1);

    let query = run_query(&engine, select()).await;
    assert_eq!(
        result(&engine, &query, None, true).await,
        json!([{"rowCount": 1, "columns": [[42], ["Jan"]]}])
    );
}
