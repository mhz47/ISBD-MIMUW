pub const MAGIC_HEADER: &[u8] = b"ISBD2";
pub const MAGIC_FOOTER: &[u8] = b"2DBSI";

/// Size of the footer length field (u64 little-endian).
pub const FOOTER_LENGTH_SIZE: usize = 8;
pub const MAX_FOOTER_SIZE: u64 = 64 * 1024 * 1024;

const COLUMN_HEADER_SIZE: usize = 13;
const PAGE_METADATA_SIZE: usize = 20;
const FOOTER_HEADER_SIZE: u64 = 16;

/// Maximum number of pages per column when all columns have the same page count.
/// Returns zero if the schema is empty or a page for every column would not fit.
pub fn max_pages_per_column<'a>(column_names: impl IntoIterator<Item = &'a str>) -> usize {
    let (schema_size, pages_size) = column_names.into_iter().fold(
        (FOOTER_HEADER_SIZE, 0),
        |(schema_size, pages_size), name| {
            (
                schema_size + COLUMN_HEADER_SIZE as u64 + name.len() as u64,
                pages_size + PAGE_METADATA_SIZE as u64,
            )
        },
    );
    MAX_FOOTER_SIZE
        .saturating_sub(schema_size)
        .checked_div(pages_size)
        .unwrap_or_default() as usize
}

pub(crate) fn validate_footer_size(size: u64) -> Result<(), String> {
    if size > MAX_FOOTER_SIZE {
        return Err(format!(
            "Footer size {} bytes exceeds maximum {} bytes",
            size, MAX_FOOTER_SIZE
        ));
    }
    Ok(())
}

pub(crate) fn serialized_footer_size(footer: &super::FileFooter) -> u64 {
    // Two u64 counters, then one length, type and two page counters per column.
    FOOTER_HEADER_SIZE + footer.columns.iter().map(|col| {
        COLUMN_HEADER_SIZE as u64 + col.name.len() as u64
            + 8 * col.page_offsets.len() as u64
            + 8 * col.page_compressed_sizes.len() as u64
            + 4 * col.page_row_counts.len() as u64
    }).sum::<u64>()
}

/// Serialize the footer metadata to bytes.
/// The footer contains: num_rows, num_columns, and column schemas with page offsets,
/// compressed sizes, and row counts.
pub fn serialize_footer(footer: &super::FileFooter) -> Vec<u8> {
    let mut result = Vec::new();
    
    // Number of rows (8 bytes, little-endian).
    result.extend_from_slice(&footer.num_rows.to_le_bytes());
    
    // Number of columns (8 bytes, little-endian).
    result.extend_from_slice(&footer.num_columns.to_le_bytes());
    
    // Column schemas.
    for col in &footer.columns {
        // Name length (4 bytes) + name bytes.
        let name_bytes = col.name.as_bytes();
        result.extend_from_slice(&(name_bytes.len() as u32).to_le_bytes());
        result.extend_from_slice(name_bytes);
        // Column type (1 byte: 0=Int64, 1=Boolean, 2=Varchar).
        let type_byte = match col.column_type {
            super::ColumnType::Int64 => 0u8,
            super::ColumnType::Boolean => 1u8,
            super::ColumnType::Varchar => 2u8,
        };
        result.push(type_byte);
        // Number of pages (4 bytes).
        result.extend_from_slice(&col.num_pages.to_le_bytes());
        // Page offsets.
        result.extend_from_slice(&(col.page_offsets.len() as u32).to_le_bytes());
        for offset in &col.page_offsets {
            result.extend_from_slice(&offset.to_le_bytes());
        }
        // Page compressed sizes.
        for size in &col.page_compressed_sizes {
            result.extend_from_slice(&size.to_le_bytes());
        }
        // Page row counts (4 bytes each, little-endian).
        for count in &col.page_row_counts {
            result.extend_from_slice(&count.to_le_bytes());
        }
    }
    result
}

/// Deserialize the footer metadata from bytes.
/// The footer contains: num_rows, num_columns, and column schemas with page offsets,
/// compressed sizes, and row counts.
pub fn deserialize_footer(data: &[u8]) -> Result<super::FileFooter, String> {
    validate_footer_size(data.len() as u64)?;

    let mut pos = 0;

    // Read num_rows.
    if pos + 8 > data.len() {
        return Err("File too short for num_rows".into());
    }
    let num_rows = u64::from_le_bytes(
        data[pos..pos+8].try_into().expect("num_rows is exactly 8 bytes")
    );
    pos += 8;

    // Read num_columns.
    if pos + 8 > data.len() {
        return Err("File too short for num_columns".into());
    }
    let num_columns = u64::from_le_bytes(
        data[pos..pos+8].try_into().expect("num_columns is exactly 8 bytes")
    );
    pos += 8;

    // Read column schemas.
    let max_columns = (data.len() - pos) / COLUMN_HEADER_SIZE;
    if num_columns > max_columns as u64 {
        return Err(format!(
            "Footer declares {} columns, only {} fit in the remaining bytes",
            num_columns, max_columns
        ));
    }
    let column_count = num_columns as usize;
    let mut columns = Vec::with_capacity(column_count);
    for column_idx in 0..column_count {
        // Name length.
        if pos + 4 > data.len() {
            return Err("File too short for column name length".into());
        }
        let name_len = u32::from_le_bytes(
            data[pos..pos+4].try_into().expect("name_len is exactly 4 bytes")
        ) as usize;
        pos += 4;

        // Name bytes.
        if name_len > data.len() - pos {
            return Err("File too short for column name".into());
        }
        let name = String::from_utf8(data[pos..pos+name_len].into())
            .map_err(|e| format!("Invalid UTF-8 in column name: {}", e))?;
        pos += name_len;

        // Column type.
        if pos + 1 > data.len() {
            return Err("File too short for column type".into());
        }
        let column_type = match data[pos] {
            0 => super::ColumnType::Int64,
            1 => super::ColumnType::Boolean,
            2 => super::ColumnType::Varchar,
            other => return Err(format!("Invalid column type: {}", other)),
        };
        pos += 1;

        // Number of pages (4 bytes).
        if pos + 4 > data.len() {
            return Err("File too short for num_pages".into());
        }
        let num_pages = u32::from_le_bytes(
            data[pos..pos+4].try_into().expect("num_pages is exactly 4 bytes")
        );
        pos += 4;

        // Page offsets count + offsets.
        if pos + 4 > data.len() {
            return Err("File too short for page offsets count".into());
        }
        let num_offsets = u32::from_le_bytes(
            data[pos..pos+4].try_into().expect("offsets count is exactly 4 bytes")
        );
        pos += 4;
        if num_offsets != num_pages {
            return Err(format!("Column {}: page_offsets length {} != num_pages {}",
                name, num_offsets, num_pages));
        }

        let remaining_headers = (column_count - column_idx - 1) * COLUMN_HEADER_SIZE;
        let page_bytes = (data.len() - pos).checked_sub(remaining_headers)
            .ok_or("Footer too short for remaining column headers")?;
        let max_pages = page_bytes / PAGE_METADATA_SIZE;
        if u64::from(num_offsets) > max_pages as u64 {
            return Err(format!(
                "Column {} declares {} pages, only {} fit in the remaining bytes",
                name, num_offsets, max_pages
            ));
        }
        let num_offsets = num_offsets as usize;
        let mut page_offsets = Vec::with_capacity(num_offsets);
        for _ in 0..num_offsets {
            if pos + 8 > data.len() {
                return Err("File too short for page offset".into());
            }
            page_offsets.push(u64::from_le_bytes(
                data[pos..pos+8].try_into().expect("page offset is exactly 8 bytes")
            ));
            pos += 8;
        }

        // Page compressed sizes.
        let mut page_compressed_sizes = Vec::with_capacity(num_offsets);
        for _ in 0..num_offsets {
            if pos + 8 > data.len() {
                return Err("File too short for page compressed size".into());
            }
            page_compressed_sizes.push(u64::from_le_bytes(
                data[pos..pos+8].try_into().expect("page compressed size is exactly 8 bytes")
            ));
            pos += 8;
        }

        // Page row counts (4 bytes each).
        let mut page_row_counts = Vec::with_capacity(num_offsets);
        for _ in 0..num_offsets {
            if pos + 4 > data.len() {
                return Err("File too short for page row count".into());
            }
            page_row_counts.push(u32::from_le_bytes(
                data[pos..pos+4].try_into().expect("page row count is exactly 4 bytes")
            ));
            pos += 4;
        }

        columns.push(super::ColumnSchema {
            name,
            column_type,
            num_pages,
            page_offsets,
            page_compressed_sizes,
            page_row_counts,
        });
    }

    Ok(super::FileFooter {
        num_rows,
        num_columns,
        columns,
    })
}
