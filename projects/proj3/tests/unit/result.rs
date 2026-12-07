use super::{group_batches, join_json_lines, StoredBatch};
use crate::result::write_values;

#[test]
fn result_groups_respect_int32_row_count_and_the_global_limit() {
    let max = i32::MAX as usize;
    let batches = [max - 2, 2, 3, 4].map(|row_count| StoredBatch {
        row_count,
        columns: Vec::new(),
    });
    let groups = |limit| {
        group_batches(&batches, limit)
            .map(|group| (group.batches.len(), group.row_count))
            .collect::<Vec<_>>()
    };

    assert_eq!(groups(None), [(2, max), (2, 7)]);
    assert_eq!(groups(Some(max + 4)), [(2, max), (2, 4)]);
    assert_eq!(groups(Some(max - 1)), [(2, max - 1)]);
    assert!(groups(Some(0)).is_empty());
}

#[test]
fn joins_json_lines_across_chunk_boundaries() {
    let values = [
        "comma, quote\"",
        "trailing slash\\",
        "\\\"🙂\r\n",
        "ignored",
    ];
    let mut encoded = Vec::new();
    write_values(&mut encoded, values).unwrap();
    assert!(encoded.ends_with(b"\n"));
    assert_eq!(
        encoded.split_inclusive(|&byte| byte == b'\n').count(),
        values.len()
    );

    for count in [3, values.len()] {
        let expected = serde_json::to_vec(&values[..count]).unwrap();
        for chunk_size in 1..=8 {
            let mut remaining = count;
            let mut joined = Vec::new();
            for chunk in encoded.chunks(chunk_size) {
                joined.extend_from_slice(&join_json_lines(chunk, &mut remaining));
                if remaining == 0 {
                    break;
                }
            }
            assert_eq!(remaining, 0);
            assert_eq!(joined, expected[1..expected.len() - 1]);
        }
    }
}
