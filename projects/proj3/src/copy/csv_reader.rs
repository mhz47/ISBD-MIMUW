use std::io::{self, BufRead, BufReader, Chain, Cursor, Read};

use csv_core::{ReadFieldResult, Reader};

pub(super) struct CsvReader<R: BufRead> {
    input: BufReader<Chain<Cursor<Vec<u8>>, R>>,
    initial_error: Option<io::Error>,
    parser: Reader,
    chunk: [u8; 8 * 1024],
    retained_fields: usize,
    has_header: bool,
    allow_trailing_fields: bool,
    width: Option<usize>,
    records_read: u64,
    after_cr: bool,
}

pub(super) struct CsvRecord {
    pub(super) number: u64,
    pub(super) fields: Vec<String>,
}

impl CsvRecord {
    pub(super) fn estimated_size(&self) -> usize {
        size_of::<Self>()
            + self.fields.capacity() * size_of::<String>()
            + self.fields.iter().map(String::capacity).sum::<usize>()
    }
}

impl<R: BufRead> CsvReader<R> {
    pub(super) fn new(
        mut input: R,
        retained_fields: usize,
        has_header: bool,
        allow_trailing_fields: bool,
    ) -> Self {
        // Probe the BOM without losing a short or chunked input prefix.
        let mut initial_bytes = [0; 3];
        let mut initial_len = 0;
        let mut initial_error = None;
        while initial_len < initial_bytes.len() {
            match input.read(&mut initial_bytes[initial_len..]) {
                Ok(0) => break,
                Ok(read) => initial_len += read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => {
                    initial_error = Some(error);
                    break;
                }
            }
        }
        let prefix = if initial_len == initial_bytes.len() && initial_bytes == [0xef, 0xbb, 0xbf] {
            Vec::new()
        } else {
            initial_bytes[..initial_len].to_vec()
        };
        Self {
            input: BufReader::new(Cursor::new(prefix).chain(input)),
            initial_error,
            parser: Reader::new(),
            chunk: [0; 8 * 1024],
            retained_fields,
            has_header,
            allow_trailing_fields,
            width: None,
            records_read: 0,
            after_cr: false,
        }
    }

    /// Reads the next data record, validating its width and UTF-8 in retained fields.
    pub(super) fn read_record(&mut self) -> Result<Option<CsvRecord>, String> {
        if let Some(error) = &self.initial_error {
            return Err(error.to_string());
        }
        if self.has_header && self.width.is_none() && self.read_row(0)?.is_none() {
            return Ok(None);
        }
        self.read_row(self.retained_fields)
    }

    fn read_row(&mut self, retained_fields: usize) -> Result<Option<CsvRecord>, String> {
        let number = self.records_read + 1;
        let mut fields = Vec::new();
        let field_count = if self.consume_empty_record().map_err(|err| err.to_string())? {
            if retained_fields > 0 {
                fields.push(String::new());
            }
            1
        } else {
            let mut count = 0;
            loop {
                let keep = count < retained_fields;
                let mut value = Vec::new();
                // Discard unmapped fields in bounded chunks instead of retaining
                // their full contents.
                let Some(record_end) = self
                    .read_field(keep.then_some(&mut value))
                    .map_err(|err| err.to_string())?
                else {
                    return Ok(None);
                };
                count += 1;
                if keep {
                    fields.push(String::from_utf8(value).map_err(|_| {
                        format!("CSV record {number}, field {count}: invalid UTF-8")
                    })?);
                }
                if record_end {
                    break count;
                }
            }
        };

        let (expected, allow_trailing) = match self.width {
            Some(width) => (width, false),
            None => (self.retained_fields, self.allow_trailing_fields),
        };
        if field_count < expected || (!allow_trailing && field_count > expected) {
            let minimum = if allow_trailing { "at least " } else { "" };
            return Err(format!(
                "CSV record {number}: has {field_count} columns, expected {minimum}{expected}"
            ));
        }
        self.width = Some(field_count);
        self.records_read = number;
        Ok(Some(CsvRecord { number, fields }))
    }

    fn consume_empty_record(&mut self) -> io::Result<bool> {
        if std::mem::take(&mut self.after_cr) && self.input.fill_buf()?.starts_with(b"\n") {
            self.input.consume(1);
        }

        // csv-core skips empty records. At a record boundary, an empty line
        // represents one empty field, including in a single-column table.
        let input = self.input.fill_buf()?;
        let Some(&terminator @ (b'\r' | b'\n')) = input.first() else {
            return Ok(false);
        };
        let end = 1;
        self.parser.read_field(&input[..end], &mut self.chunk);
        self.input.consume(end);
        self.after_cr = terminator == b'\r';
        Ok(true)
    }

    fn read_field(&mut self, mut value: Option<&mut Vec<u8>>) -> io::Result<Option<bool>> {
        // Continue parsing across input chunks while retaining bytes only for mapped fields.
        loop {
            let input = self.input.fill_buf()?;
            let (state, consumed, written) = self.parser.read_field(input, &mut self.chunk);
            if let Some(value) = &mut value {
                value.extend_from_slice(&self.chunk[..written]);
            }
            let ended_with_cr = input[..consumed].ends_with(b"\r");
            self.input.consume(consumed);

            match state {
                ReadFieldResult::Field { record_end } => {
                    self.after_cr = record_end && ended_with_cr;
                    return Ok(Some(record_end));
                }
                ReadFieldResult::End => return Ok(None),
                ReadFieldResult::InputEmpty | ReadFieldResult::OutputFull => {}
            }
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/csv_reader.rs"]
mod tests;
