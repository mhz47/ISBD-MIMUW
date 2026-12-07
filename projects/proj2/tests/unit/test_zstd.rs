use isbd_dbms::encoding::varchar::{encode_varchar_page, decode_varchar_page};
use isbd_dbms::format::VarcharValues;

#[test]
fn test_varchar_empty() {
    let values: VarcharValues = std::iter::empty::<&str>().collect();
    let encoded = encode_varchar_page(&values, 0..values.len()).unwrap();
    let decoded = decode_varchar_page(&encoded, values.len()).unwrap();
    assert!(decoded.is_empty());
}

#[test]
fn test_varchar_simple() {
    let values: VarcharValues = ["hello", "world"].into_iter().collect();
    let encoded = encode_varchar_page(&values, 0..values.len()).unwrap();
    let decoded = decode_varchar_page(&encoded, values.len()).unwrap();
    assert_eq!(decoded, values);
}

#[test]
fn test_varchar_empty_strings() {
    let values: VarcharValues = ["", "a", ""].into_iter().collect();
    let encoded = encode_varchar_page(&values, 0..values.len()).unwrap();
    let decoded = decode_varchar_page(&encoded, values.len()).unwrap();
    assert_eq!(decoded, values);
}

#[test]
fn test_varchar_long() {
    let values: VarcharValues = ["a".repeat(10000), "b".repeat(5000)].into_iter().collect();
    let encoded = encode_varchar_page(&values, 0..values.len()).unwrap();
    let decoded = decode_varchar_page(&encoded, values.len()).unwrap();
    assert_eq!(decoded, values);
}

#[test]
fn test_varchar_very_short_strings() {
    let values: VarcharValues = (0..256).map(|i| (i as u8 as char).to_string()).collect();
    let encoded = encode_varchar_page(&values, 0..values.len()).unwrap();
    let decoded = decode_varchar_page(&encoded, values.len()).unwrap();
    assert_eq!(decoded, values);
}

#[test]
fn test_varchar_very_long_string() {
    let values: VarcharValues = ["A".repeat(1_000_000)].into_iter().collect();
    let encoded = encode_varchar_page(&values, 0..values.len()).unwrap();
    let decoded = decode_varchar_page(&encoded, values.len()).unwrap();
    assert_eq!(decoded, values);
}

#[test]
fn test_varchar_repetitive_strings() {
    let values: VarcharValues = ["hello"; 1000].into_iter().collect();
    let raw_size = values.as_bytes().len();
    let encoded = encode_varchar_page(&values, 0..values.len()).unwrap();
    let decoded = decode_varchar_page(&encoded, values.len()).unwrap();
    assert_eq!(decoded, values);
    assert!(encoded.len() < raw_size,
        "Compressed size ({}) should be smaller than raw size ({})",
        encoded.len(), raw_size);
}

#[test]
fn test_varchar_page_offsets() {
    let values = ["prefix", "hello", "", "café", "suffix"].into_iter().collect();
    let encoded = encode_varchar_page(&values, 1..4).unwrap();
    let raw = zstd::decode_all(encoded.as_slice()).unwrap();
    let expected: Vec<u8> = [0, 5, 0, 5].into_iter()
        .chain("hellocafé".bytes())
        .collect();
    assert_eq!(raw, expected);

    let decoded = decode_varchar_page(&encoded, 3).unwrap();
    assert_eq!(decoded.iter().collect::<Vec<_>>(), ["hello", "", "café"]);
}

#[test]
fn test_varchar_invalid_offsets() {
    // The last delta overflows after u64::MAX.
    let mut overflowing_offsets = vec![0];
    overflowing_offsets.extend([0xff; 9]);
    overflowing_offsets.extend([1, 1]);

    for (deltas, num_rows, text) in [
        (&[1, 2][..], 1, "abc"),
        (&[0, 5][..], 1, "abc"),
        (&[0, 1, 1][..], 2, "é"),
        (overflowing_offsets.as_slice(), 2, ""),
    ] {
        let mut raw = deltas.to_vec();
        raw.extend_from_slice(text.as_bytes());
        let encoded = zstd::encode_all(raw.as_slice(), 3).unwrap();
        let err = decode_varchar_page(&encoded, num_rows).unwrap_err();
        assert!(err.contains("Invalid VARCHAR offsets"), "Unexpected error for {:?}: {}", deltas, err);
    }
}

#[test]
fn test_varchar_invalid_offset_varint() {
    let mut raw = [0x80; 10];
    raw[9] = 0x02;
    let encoded = zstd::encode_all(raw.as_slice(), 3).unwrap();
    let err = decode_varchar_page(&encoded, 0).unwrap_err();
    assert!(err.contains("Varint too long"));
}
