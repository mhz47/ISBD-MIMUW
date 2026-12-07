use std::io::BufReader;

use super::CsvReader;

#[test]
fn preserves_blank_records_and_quoted_values_across_small_buffers() {
    let input = "\r\n\"Ala, \"\"Ola\"\"\r\nJan\"\r\n\rEwa";
    for capacity in 1..=4 {
        let mut reader = CsvReader::new(
            BufReader::with_capacity(capacity, input.as_bytes()),
            1,
            false,
            false,
        );
        let rows = std::iter::from_fn(|| reader.read_record().transpose())
            .map(|row| {
                let row = row.unwrap();
                row.fields.into_iter().next().unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(rows, ["", "Ala, \"Ola\"\r\nJan", "", "Ewa"]);
    }
}

#[test]
fn preserves_whitespace_and_empty_fields_when_the_last_record_has_no_crlf() {
    let input = "\u{fefe},  padding ,\"\"\"quote\"\"\"\r\nlast,,";
    let mut reader = CsvReader::new(
        BufReader::with_capacity(1, input.as_bytes()),
        3,
        false,
        false,
    );

    let first = reader.read_record().unwrap().unwrap();
    assert_eq!(first.fields, ["\u{fefe}", "  padding ", "\"quote\""]);
    let last = reader.read_record().unwrap().unwrap();
    assert_eq!(last.fields, ["last", "", ""]);
    assert!(reader.read_record().unwrap().is_none());
}

#[test]
fn strips_utf8_bom_before_parsing_first_record_with_or_without_a_header() {
    let cases: [(&[u8], bool, [&str; 2]); 2] = [
        (&b"\xef\xbb\xbf42,Ala\r\n"[..], false, ["42", "Ala"]),
        (
            &b"\xef\xbb\xbf\"column, name\",id\r\n42,Ala\r\n"[..],
            true,
            ["42", "Ala"],
        ),
    ];

    for (input, has_header, expected) in cases {
        for capacity in 1..=4 {
            let mut reader = CsvReader::new(
                BufReader::with_capacity(capacity, input),
                2,
                has_header,
                false,
            );
            let record = reader.read_record().unwrap().unwrap();
            assert_eq!(record.fields, expected);
            assert!(reader.read_record().unwrap().is_none());
        }
    }
}

#[test]
fn counts_trailing_fields_and_keeps_selected_fields_in_csv_order() {
    let input = "name,id,comment,extra\r\n\"Jan, J.\",1,\"🙂\r\n\"\"comment\"\"\",\r\nAla,2,,skip";
    let mut reader = CsvReader::new(BufReader::with_capacity(3, input.as_bytes()), 2, true, true);
    let record = reader.read_record().unwrap().unwrap();
    assert_eq!(record.fields, ["Jan, J.", "1"]);
    let next = reader.read_record().unwrap().unwrap();
    assert_eq!(next.fields, ["Ala", "2"]);
    assert!(reader.read_record().unwrap().is_none());
}

#[test]
fn validates_first_record_width_with_and_without_a_header() {
    for has_header in [false, true] {
        let input = b"one,two,three\r\n".as_slice();
        let mut exact = CsvReader::new(input, 2, has_header, false);
        assert!(exact
            .read_record()
            .err()
            .unwrap()
            .contains("has 3 columns, expected 2"));

        let input = b"one,two\r\n".as_slice();
        let mut mapped = CsvReader::new(input, 3, has_header, true);
        assert!(mapped
            .read_record()
            .err()
            .unwrap()
            .contains("has 2 columns, expected at least 3"));
    }
}

#[test]
fn rejects_invalid_utf8_in_a_selected_field() {
    let mut reader = CsvReader::new(b"1,\xff\n".as_slice(), 2, false, false);
    assert!(reader.read_record().err().unwrap().contains("UTF-8"));

    let mut reader = CsvReader::new(b"\xef\n".as_slice(), 1, false, false);
    assert!(reader.read_record().err().unwrap().contains("UTF-8"));
}
