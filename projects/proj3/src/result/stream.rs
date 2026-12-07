use std::{
    io::{self, SeekFrom},
    sync::Arc,
};

use async_stream::try_stream;
use bytes::{Bytes, BytesMut};
use futures_core::Stream;
use memchr::memchr_iter;
use tokio::{
    fs::File,
    io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, BufReader},
};

use super::{ResultFile, StoredBatch};

// Bound response buffering independently of the size of the stored result.
const READ_CHUNK_BYTES: usize = 64 * 1024;

#[cfg(test)]
#[path = "../../tests/unit/result.rs"]
mod tests;

impl ResultFile {
    /// Streams the requested row prefix as API JSON without loading the complete result.
    pub(crate) async fn stream_json(
        self: Arc<Self>,
        row_limit: Option<usize>,
    ) -> io::Result<impl Stream<Item = io::Result<Bytes>>> {
        // The handler can claim a flush once the stream owns an open file.
        let file = File::open(&self.path).await?;
        Ok(try_stream! {
            if row_limit == Some(0) {
                // Each empty column would match every type in OpenAPI's oneOf.
                let response: &[u8] = if self.batches.is_empty() {
                    b"[]"
                } else {
                    b"[{\"rowCount\":0,\"columns\":[]}]"
                };
                yield Bytes::from_static(response);
                return;
            }

            let mut input = BufReader::with_capacity(READ_CHUNK_BYTES, file);
            yield Bytes::from_static(b"[");
            for (index, group) in group_batches(&self.batches, row_limit).enumerate() {
                let separator = if index == 0 { "" } else { "," };
                yield Bytes::from(format!(
                    "{separator}{{\"rowCount\":{},\"columns\":[",
                    group.row_count
                ));

                for column_index in 0..group.batches[0].columns.len() {
                    let opening: &'static [u8] = if column_index == 0 { b"[" } else { b",[" };
                    yield Bytes::from_static(opening);
                    let mut remaining = group.row_count;
                    for (batch_index, batch) in group.batches.iter().enumerate() {
                        if batch_index > 0 {
                            yield Bytes::from_static(b",");
                        }
                        let column = &batch.columns[column_index];
                        let mut rows = batch.row_count.min(remaining);
                        let full_column = rows == batch.row_count;
                        remaining -= rows;
                        input.seek(SeekFrom::Start(column.offset)).await?;
                        let mut contents = (&mut input).take(column.length);
                        while rows > 0 {
                            let chunk = contents.fill_buf().await?;
                            if chunk.is_empty() {
                                Err(io::Error::new(io::ErrorKind::UnexpectedEof, "Truncated result column"))?;
                            }
                            let chunk = join_json_lines(chunk, &mut rows);
                            // The response omits the last newline, including when it begins a chunk.
                            contents.consume(chunk.len() + usize::from(rows == 0));
                            if !chunk.is_empty() {
                                yield chunk;
                            }
                        }
                        if full_column && contents.limit() != 0 {
                            Err(io::Error::new(io::ErrorKind::InvalidData, "Extra data in result column"))?;
                        }
                    }
                    yield Bytes::from_static(b"]");
                }
                yield Bytes::from_static(b"]}");
            }
            yield Bytes::from_static(b"]");
        })
    }
}

fn join_json_lines(chunk: &[u8], rows: &mut usize) -> Bytes {
    // Compact JSON escapes newlines inside strings, so every literal LF ends a value.
    let mut output = BytesMut::from(chunk);
    for end in memchr_iter(b'\n', chunk) {
        *rows -= 1;
        if *rows == 0 {
            output.truncate(end);
            break;
        }
        output[end] = b',';
    }
    output.freeze()
}

struct OutputGroup<'a> {
    batches: &'a [StoredBatch],
    row_count: usize,
}

fn group_batches(
    mut batches: &[StoredBatch],
    row_limit: Option<usize>,
) -> impl Iterator<Item = OutputGroup<'_>> {
    // PIT v1 reads the first result object. Start a new group only if rowCount
    // would exceed int32. The index contains nonempty pages that fit in int32.
    let mut remaining = row_limit;
    std::iter::from_fn(move || {
        let mut row_count = 0;
        let mut batch_count = 0;
        let limit = remaining.unwrap_or(usize::MAX);
        for batch in batches {
            let count = batch.row_count.min(limit - row_count);
            if count == 0 || count > i32::MAX as usize - row_count {
                break;
            }
            row_count += count;
            batch_count += 1;
        }
        if batch_count == 0 {
            return None;
        }
        let (group, rest) = batches.split_at(batch_count);
        batches = rest;
        if let Some(remaining) = &mut remaining {
            *remaining -= row_count;
        }
        Some(OutputGroup {
            batches: group,
            row_count,
        })
    })
}
