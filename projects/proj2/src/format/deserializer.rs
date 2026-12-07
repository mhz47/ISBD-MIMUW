use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use super::{Batch, ColumnBatch, Int64ColumnBatch, BooleanColumnBatch, VarcharColumnBatch, ColumnType, PAGE_SIZE};
use super::footer::{MAGIC_HEADER, MAGIC_FOOTER, FOOTER_LENGTH_SIZE, deserialize_footer, validate_footer_size};
use crate::encoding;

/// Streaming iterator over batches from an ISBD file.
/// Each batch reads one page per column.
pub struct BatchIterator {
    file: File,
    footer: super::FileFooter,
    footer_start: u64,
    current_page_idx: usize,
    remaining_rows_without_columns: u64,
    failed: bool,
}

impl BatchIterator {
    pub fn new(path: impl AsRef<Path>) -> Result<Self, String> {
        let mut file = File::open(path).map_err(|e| format!("Failed to open file: {}", e))?;
        
        // Get file size.
        let file_size = file.metadata().map_err(|e| format!("Failed to get file metadata: {}", e))?
            .len();
        
        // Check minimum size: MAGIC_HEADER + footer_length + footer + MAGIC_FOOTER.
        let min_size = MAGIC_HEADER.len() + FOOTER_LENGTH_SIZE + MAGIC_FOOTER.len();
        if file_size < min_size as u64 {
            return Err("File too short".into());
        }
        
        // Read and verify magic header.
        file.seek(SeekFrom::Start(0))
            .map_err(|e| format!("Failed to seek to start: {}", e))?;
        let mut magic_buf = [0u8; MAGIC_HEADER.len()];
        file.read_exact(&mut magic_buf)
            .map_err(|e| format!("Failed to read magic header: {}", e))?;
        if magic_buf.as_slice() != MAGIC_HEADER {
            return Err(format!("Invalid magic header: expected {:?}, got {:?}", MAGIC_HEADER, &magic_buf));
        }
        
        // Read and verify magic footer.
        file.seek(SeekFrom::End(-(MAGIC_FOOTER.len() as i64)))
            .map_err(|e| format!("Failed to seek to footer: {}", e))?;
        let mut footer_magic_buf = [0u8; MAGIC_FOOTER.len()];
        file.read_exact(&mut footer_magic_buf)
            .map_err(|e| format!("Failed to read magic footer: {}", e))?;
        if footer_magic_buf.as_slice() != MAGIC_FOOTER {
            return Err(format!("Invalid magic footer: expected {:?}, got {:?}", MAGIC_FOOTER, &footer_magic_buf));
        }
        
        // Read footer length.
        let footer_length_pos = file_size - (MAGIC_FOOTER.len() + FOOTER_LENGTH_SIZE) as u64;
        file.seek(SeekFrom::Start(footer_length_pos))
            .map_err(|e| format!("Failed to seek to footer length: {}", e))?;
        let mut footer_len_buf = [0u8; FOOTER_LENGTH_SIZE];
        file.read_exact(&mut footer_len_buf)
            .map_err(|e| format!("Failed to read footer length: {}", e))?;
        let footer_length = u64::from_le_bytes(footer_len_buf);
        validate_footer_size(footer_length)?;
        
        // Read footer metadata.
        let footer_data_pos = footer_length_pos.checked_sub(footer_length)
            .filter(|&pos| pos >= MAGIC_HEADER.len() as u64)
            .ok_or("Invalid footer length")?;
        file.seek(SeekFrom::Start(footer_data_pos))
            .map_err(|e| format!("Failed to seek to footer data: {}", e))?;
        let mut footer_data = vec![0u8; footer_length as usize];
        file.read_exact(&mut footer_data)
            .map_err(|e| format!("Failed to read footer data: {}", e))?;
        
        let footer = deserialize_footer(&footer_data)?;
        if let Some(first) = footer.columns.first() {
            for (page_idx, &row_count) in first.page_row_counts.iter().enumerate() {
                if row_count as usize > PAGE_SIZE {
                    return Err(format!("Page {} has {} rows, maximum is {}", page_idx, row_count, PAGE_SIZE));
                }
            }
            for column in &footer.columns[1..] {
                if column.page_row_counts != first.page_row_counts {
                    return Err(format!("Column {:?} has inconsistent page row counts", column.name));
                }
            }
            let row_count: u64 = first.page_row_counts.iter().copied().map(u64::from).sum();
            if row_count != footer.num_rows {
                return Err(format!("Pages contain {} rows, footer declares {}", row_count, footer.num_rows));
            }
        }
        
        let remaining_rows_without_columns = if footer.columns.is_empty() {
            footer.num_rows
        } else {
            0
        };
        Ok(BatchIterator {
            file,
            footer,
            footer_start: footer_data_pos,
            current_page_idx: 0,
            remaining_rows_without_columns,
            failed: false,
        })
    }

    /// Column metadata from the file footer, in storage order.
    pub fn columns(&self) -> &[super::ColumnSchema] {
        &self.footer.columns
    }

    fn next_batch(&mut self) -> Option<Result<Batch, String>> {
        let Some(first_column) = self.footer.columns.first() else {
            if self.remaining_rows_without_columns == 0 {
                return None;
            }
            let num_rows = self.remaining_rows_without_columns.min(PAGE_SIZE as u64);
            self.remaining_rows_without_columns -= num_rows;
            return Some(Ok(Batch {
                columns: Vec::new(),
                num_rows: num_rows as usize,
            }));
        };
        // The footer validation ensures every column has the same page row counts.
        let page_idx = self.current_page_idx;
        let page_row_count = *first_column.page_row_counts.get(page_idx)? as usize;
        
        for column in &self.footer.columns {
            if let Err(err) = validate_page(column, page_idx, page_row_count, self.footer_start) {
                return Some(Err(err));
            }
        }
        let mut columns = Vec::with_capacity(self.footer.columns.len());
        for col_schema in &self.footer.columns {
            let col_data = match read_page(&mut self.file, col_schema, page_idx, page_row_count) {
                Ok(d) => d,
                Err(e) => return Some(Err(e)),
            };
            if col_data.len() != page_row_count {
                return Some(Err(format!(
                    "Column {:?} page {} has {} values, expected {}",
                    col_schema.name, page_idx, col_data.len(), page_row_count
                )));
            }
            columns.push(col_data);
        }
        
        self.current_page_idx += 1;
        
        Some(Ok(Batch {
            columns,
            num_rows: page_row_count,
        }))
    }
}

impl Iterator for BatchIterator {
    type Item = Result<Batch, String>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed {
            return None;
        }

        let batch = self.next_batch();
        if matches!(batch.as_ref(), Some(Err(_))) {
            self.failed = true;
        }
        batch
    }
}

fn validate_page(
    col_schema: &super::ColumnSchema,
    page_idx: usize,
    page_row_count: usize,
    footer_start: u64,
) -> Result<(), String> {
    let offset = col_schema.page_offsets[page_idx];
    let size = col_schema.page_compressed_sizes[page_idx];
    let data_start = MAGIC_HEADER.len() as u64;
    if offset < data_start || !offset.checked_add(size).is_some_and(|end| end <= footer_start) {
        return Err(format!(
            "Column {:?} page {} (offset {}, size {}) is outside the data region {}..{}",
            col_schema.name, page_idx, offset, size, data_start, footer_start
        ));
    }
    isize::try_from(size)
        .map_err(|_| format!("Page size {} exceeds the supported buffer size", size))?;
    if col_schema.column_type == ColumnType::Boolean {
        let expected_bytes = page_row_count.div_ceil(8);
        if size != expected_bytes as u64 {
            return Err(format!(
                "Column {:?} page {} has {} bytes, expected {}",
                col_schema.name, page_idx, size, expected_bytes
            ));
        }
    } else if col_schema.column_type == ColumnType::Int64 {
        // Each value occupies one to ten bytes after ZigZag and VLE encoding.
        let min_bytes = page_row_count as u64;
        let max_bytes = 10 * min_bytes;
        if !(min_bytes..=max_bytes).contains(&size) {
            return Err(format!(
                "INT64 column {:?} page {page_idx} has {size} bytes, expected {min_bytes}..={max_bytes}",
                col_schema.name
            ));
        }
    }
    Ok(())
}
    
/// Read and decode a page after checking its location and size in the footer.
fn read_page(
    file: &mut File,
    col_schema: &super::ColumnSchema,
    page_idx: usize,
    page_row_count: usize,
) -> Result<ColumnBatch, String> {
    let offset = col_schema.page_offsets[page_idx];
    let size = col_schema.page_compressed_sizes[page_idx] as usize;
    let page_data = read_bytes_at(file, offset, size)?;
    
    match col_schema.column_type {
        ColumnType::Int64 => {
            let values = encoding::decode_int64_page(&page_data)?;
            Ok(ColumnBatch::Int64(Int64ColumnBatch {
                name: col_schema.name.clone(),
                values,
            }))
        }
        ColumnType::Boolean => {
            let values = encoding::unpack_bits(&page_data, page_row_count)?;
            Ok(ColumnBatch::Boolean(BooleanColumnBatch {
                name: col_schema.name.clone(),
                values,
            }))
        }
        ColumnType::Varchar => {
            let values = encoding::decode_varchar_page(&page_data, page_row_count)?;
            Ok(ColumnBatch::Varchar(VarcharColumnBatch {
                name: col_schema.name.clone(),
                values,
            }))
        }
    }
}

/// Read a specific number of bytes from the file at a given offset.
fn read_bytes_at(file: &mut File, offset: u64, len: usize) -> Result<Vec<u8>, String> {
    if len == 0 {
        return Ok(Vec::new());
    }
    
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("Failed to seek to offset {}: {}", offset, e))?;
    
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf)
        .map_err(|e| format!("Failed to read {} bytes at offset {}: {}", len, offset, e))?;
    
    Ok(buf)
}
