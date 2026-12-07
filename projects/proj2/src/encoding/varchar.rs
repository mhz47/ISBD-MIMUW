use std::io::Read;
use std::ops::Range;

use super::vle::{encode_varint_u64, read_varint_u64};
use crate::format::VarcharValues;

/// Encode one page as a Zstd frame of unsigned offset deltas followed by UTF-8 bytes.
pub fn encode_varchar_page(values: &VarcharValues, rows: Range<usize>) -> Result<Vec<u8>, String> {
    if rows.start > rows.end || rows.end > values.len() {
        return Err("VARCHAR page row range out of bounds".into());
    }

    let offsets = values.offsets();
    let start = offsets[rows.start];
    let end = offsets[rows.end];
    let page_offsets = &offsets[rows.start..=rows.end];
    let mut encoded_offsets = Vec::with_capacity(page_offsets.len());
    let mut previous = start;
    for &offset in page_offsets {
        encode_varint_u64(&mut encoded_offsets, (offset - previous) as u64);
        previous = offset;
    }
    let text = &values.as_bytes()[start..end];
    zstd::encode_all(encoded_offsets.as_slice().chain(text), 3)
        .map_err(|e| format!("Zstd compression failed: {}", e))
}

/// Decode the offset table and the shared string buffer of one page.
pub fn decode_varchar_page(data: &[u8], num_rows: usize) -> Result<VarcharValues, String> {
    let mut decoder = zstd::stream::read::Decoder::new(data)
        .map_err(|e| format!("Zstd decompression failed: {}", e))?;
    let mut offsets = Vec::new();
    let mut offset = 0u64;
    for _ in 0..=num_rows {
        let delta = read_varint_u64(&mut decoder)?;
        offset = offset.checked_add(delta).ok_or("Invalid VARCHAR offsets")?;
        offsets.push(usize::try_from(offset).map_err(|_| "Invalid VARCHAR offsets")?);
    }

    let mut text = String::new();
    decoder.read_to_string(&mut text)
        .map_err(|e| format!("Failed to read VARCHAR text: {}", e))?;
    VarcharValues::from_parts(text, offsets)
}

