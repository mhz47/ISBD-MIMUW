use isbd_dbms::encoding::encode_int64_page;
use isbd_dbms::format::{Batch, ColumnBatch, ColumnSchema, ColumnType, FileFooter, Int64ColumnBatch, serializer::serialize_to_file, BatchIterator, PAGE_SIZE};
use isbd_dbms::format::footer::{MAGIC_HEADER, MAGIC_FOOTER, MAX_FOOTER_SIZE, serialize_footer};

#[test]
fn test_corrupted_magic_header() {
    // Create a valid file, then corrupt the magic header.
    let batch = Batch {
        columns: vec![ColumnBatch::Int64(Int64ColumnBatch {
            name: "v".to_string(),
            values: vec![1, 2, 3],
        })],
        num_rows: 3,
    };
    let tmp = "/tmp/test_corrupted_header.isbd";
    let iter = std::iter::once(Ok(batch));
    serialize_to_file(iter, tmp).unwrap();

    // Corrupt magic header.
    let mut data = std::fs::read(tmp).unwrap();
    data[0] = b'X'; // Change 'I' to 'X'
    std::fs::write(tmp, &data).unwrap();

    let result = BatchIterator::new(tmp);
    assert!(result.is_err());
    match result {
        Err(e) => assert!(e.contains("Invalid magic header")),
        Ok(_) => panic!("Expected error"),
    }

    std::fs::remove_file(tmp).ok();
}

#[test]
fn test_truncated_file() {
    let batch = Batch {
        columns: vec![ColumnBatch::Int64(Int64ColumnBatch {
            name: "v".to_string(),
            values: vec![1, 2, 3],
        })],
        num_rows: 3,
    };
    let tmp = "/tmp/test_truncated.isbd";
    let iter = std::iter::once(Ok(batch));
    serialize_to_file(iter, tmp).unwrap();

    // Truncate the file (remove footer and some data).
    let data = std::fs::read(tmp).unwrap();
    std::fs::write(tmp, &data[..data.len() / 2]).unwrap();

    let result = BatchIterator::new(tmp);
    assert!(result.is_err());

    std::fs::remove_file(tmp).ok();
}

#[test]
fn test_empty_file() {
    let tmp = "/tmp/test_empty.isbd";
    std::fs::write(tmp, "").unwrap();

    let result = BatchIterator::new(tmp);
    assert!(result.is_err());

    std::fs::remove_file(tmp).ok();
}

#[test]
fn test_nonexistent_file() {
    let result = BatchIterator::new("/tmp/does_not_exist_12345.isbd");
    assert!(result.is_err());
}

#[test]
fn test_serialize_empty_batches() {
    let iter = std::iter::empty::<Result<Batch, String>>();
    let result = serialize_to_file(iter, "/tmp/test_empty_batches.isbd");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("No batches"));
}

fn write_pages(path: &str, num_rows: u64, pages: &[(&str, ColumnType, u32, &[u8])]) {
    let mut data = MAGIC_HEADER.to_vec();
    let columns = pages.iter().map(|(name, column_type, row_count, bytes)| {
        let offset = data.len() as u64;
        data.extend_from_slice(bytes);
        ColumnSchema {
            name: name.to_string(),
            column_type: column_type.clone(),
            num_pages: 1,
            page_offsets: vec![offset],
            page_compressed_sizes: vec![bytes.len() as u64],
            page_row_counts: vec![*row_count],
        }
    }).collect();
    write_file_with_footer(path, data, &FileFooter {
        num_rows,
        num_columns: pages.len() as u64,
        columns,
    });
}

fn write_file_with_footer(path: &str, mut data: Vec<u8>, footer: &FileFooter) {
    let footer = serialize_footer(footer);
    data.extend_from_slice(&footer);
    data.extend_from_slice(&(footer.len() as u64).to_le_bytes());
    data.extend_from_slice(MAGIC_FOOTER);
    std::fs::write(path, data).unwrap();
}

#[test]
fn test_deserialize_oversized_page() {
    let tmp = "/tmp/test_oversized_page.isbd";
    let rows = PAGE_SIZE + 1;
    let values = encode_int64_page(&vec![1; rows]);
    write_pages(tmp, rows as u64, &[("id", ColumnType::Int64, rows as u32, &values)]);

    let err = BatchIterator::new(tmp).err().expect("Expected oversized page to fail");
    assert!(err.contains("maximum"));
    std::fs::remove_file(tmp).ok();
}

#[test]
fn test_deserialize_inconsistent_page_row_counts() {
    let tmp = "/tmp/test_inconsistent_page_rows.isbd";
    let one = encode_int64_page(&[1]);
    let two = encode_int64_page(&[2, 3]);
    write_pages(tmp, 1, &[
        ("x", ColumnType::Int64, 1, &one),
        ("y", ColumnType::Int64, 2, &two),
    ]);

    let err = BatchIterator::new(tmp).err().expect("Expected inconsistent counts to fail");
    assert!(err.contains("inconsistent page row counts"));
    std::fs::remove_file(tmp).ok();
}

#[test]
fn test_deserialize_missing_page_values() {
    let tmp = "/tmp/test_missing_page_values.isbd";
    let values = encode_int64_page(&[1]);
    write_pages(tmp, 2, &[("id", ColumnType::Int64, 2, &values)]);

    let err = BatchIterator::new(tmp).unwrap().next().unwrap().unwrap_err();
    assert!(err.contains("has 1 values, expected 2"));
    std::fs::remove_file(tmp).ok();
}

#[test]
fn test_deserialize_boolean_page_wrong_size() {
    let tmp = "/tmp/test_boolean_page_wrong_size.isbd";
    write_pages(tmp, 1, &[("flag", ColumnType::Boolean, 1, &[1, 0])]);

    let err = BatchIterator::new(tmp).unwrap().next().unwrap().unwrap_err();
    assert!(err.contains("has 2 bytes, expected 1"));
    std::fs::remove_file(tmp).ok();
}

#[test]
fn test_deserialize_page_outside_data_region() {
    let tmp = "/tmp/test_page_outside_data_region.isbd";
    let data_start = MAGIC_HEADER.len() as u64;
    for (offset, size) in [(data_start - 1, 1), (data_start, 2), (data_start, u64::MAX)] {
        let mut data = MAGIC_HEADER.to_vec();
        data.push(0);
        let footer = FileFooter {
            num_rows: 1,
            num_columns: 1,
            columns: vec![ColumnSchema {
                name: "flag".to_string(),
                column_type: ColumnType::Boolean,
                num_pages: 1,
                page_offsets: vec![offset],
                page_compressed_sizes: vec![size],
                page_row_counts: vec![1],
            }],
        };
        write_file_with_footer(tmp, data, &footer);

        let err = BatchIterator::new(tmp).unwrap().next().unwrap().unwrap_err();
        assert!(err.contains("outside the data region"));
    }
    std::fs::remove_file(tmp).ok();
}

#[test]
fn test_deserialize_oversized_footer() {
    let tmp = "/tmp/test_oversized_read_footer.isbd";
    let mut data = MAGIC_HEADER.to_vec();
    data.extend_from_slice(&(MAX_FOOTER_SIZE + 1).to_le_bytes());
    data.extend_from_slice(MAGIC_FOOTER);
    std::fs::write(tmp, data).unwrap();

    let err = BatchIterator::new(tmp).err().expect("Expected oversized footer to fail");
    assert!(err.contains("Footer size"));
    std::fs::remove_file(tmp).ok();
}
