// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the byte cursor (`wire::cursor`).
//!
//! Every protocol read goes through `Reader`, so the cursor must be strictly
//! bounds-checked: short input yields `Truncated { needed, available }` and
//! never panics. `Writer` mirrors the same byte order (little-endian) and is
//! the only encoder used by the frame and packet layers.

use lauterbach_trace32_mcp::wire::cursor::{CursorError, Reader, Writer};

#[test]
fn reader_decodes_little_endian_integers() {
    let data = [
        0xaa, // u8
        0x34, 0x12, // u16 = 0x1234
        0x78, 0x56, 0x34, 0x12, // u32 = 0x12345678
        0xef, 0xcd, 0xab, 0x89, 0x67, 0x45, 0x23, 0x01, // u64 = 0x0123456789abcdef
    ];
    let mut reader = Reader::new(&data);
    assert_eq!(reader.u8().unwrap(), 0xaa);
    assert_eq!(reader.u16_le().unwrap(), 0x1234);
    assert_eq!(reader.u32_le().unwrap(), 0x1234_5678);
    assert_eq!(reader.u64_le().unwrap(), 0x0123_4567_89ab_cdef);
    assert_eq!(reader.remaining(), 0);
}

#[test]
fn reader_bytes_returns_exactly_requested_and_tracks_remaining() {
    let data = [1, 2, 3, 4];
    let mut reader = Reader::new(&data);
    assert_eq!(reader.remaining(), 4);

    assert_eq!(reader.bytes(2).unwrap(), &[1, 2]);
    assert_eq!(reader.remaining(), 2);

    // A zero-length read succeeds at any position and consumes nothing.
    assert_eq!(reader.bytes(0).unwrap(), &[] as &[u8]);
    assert_eq!(reader.remaining(), 2);

    assert_eq!(reader.bytes(2).unwrap(), &[3, 4]);
    assert_eq!(reader.remaining(), 0);

    // A zero-length read at the very end still succeeds.
    assert_eq!(reader.bytes(0).unwrap(), &[] as &[u8]);
    assert_eq!(reader.remaining(), 0);
}

#[test]
fn reader_reports_truncation_one_byte_short() {
    let mut reader = Reader::new(&[0u8; 3]);
    assert_eq!(reader.u16_le().unwrap(), 0);
    match reader.u16_le() {
        Err(CursorError::Truncated { needed, available }) => {
            assert_eq!(needed, 2);
            assert_eq!(available, 1);
        }
        other => panic!("expected Truncated, got {other:?}"),
    }
    // A failed read consumes nothing.
    assert_eq!(reader.remaining(), 1);
}

#[test]
fn reader_reports_truncation_for_each_integer_width() {
    let mut reader = Reader::new(&[]);
    match reader.u8() {
        Err(CursorError::Truncated { needed, available }) => {
            assert_eq!((needed, available), (1, 0));
        }
        other => panic!("expected Truncated, got {other:?}"),
    }

    let mut reader = Reader::new(&[0u8; 3]);
    match reader.u32_le() {
        Err(CursorError::Truncated { needed, available }) => {
            assert_eq!((needed, available), (4, 3));
        }
        other => panic!("expected Truncated, got {other:?}"),
    }

    let mut reader = Reader::new(&[0u8; 7]);
    match reader.u64_le() {
        Err(CursorError::Truncated { needed, available }) => {
            assert_eq!((needed, available), (8, 7));
        }
        other => panic!("expected Truncated, got {other:?}"),
    }
}

#[test]
fn truncated_error_message_reports_needed_and_available() {
    let mut reader = Reader::new(&[0u8; 3]);
    let message = reader.u32_le().unwrap_err().to_string();
    assert!(message.contains("needed 4"), "message was {message:?}");
    assert!(message.contains("3 available"), "message was {message:?}");
}

#[test]
fn reader_rejects_impossible_length_without_panicking() {
    let mut reader = Reader::new(&[1, 2, 3]);
    match reader.bytes(usize::MAX) {
        Err(CursorError::Truncated { needed, available }) => {
            assert_eq!(needed, usize::MAX);
            assert_eq!(available, 3);
        }
        other => panic!("expected Truncated, got {other:?}"),
    }
    assert_eq!(reader.remaining(), 3);
}

#[test]
fn reader_rest_consumes_the_tail() {
    let data = [1, 2, 3, 4, 5];
    let mut reader = Reader::new(&data);
    assert_eq!(reader.bytes(2).unwrap(), &[1, 2]);
    assert_eq!(reader.rest(), &[3, 4, 5]);
    assert_eq!(reader.remaining(), 0);
    assert_eq!(reader.rest(), &[] as &[u8]);
}

#[test]
fn writer_serializes_little_endian_and_appends() {
    let mut writer = Writer::new();
    assert_eq!(writer.len(), 0);
    assert!(writer.is_empty());

    writer.u8(0xaa);
    writer.u16_le(0x1234);
    writer.u32_le(0x1234_5678);
    writer.u64_le(0x0123_4567_89ab_cdef);
    writer.bytes(&[0xde, 0xad]);

    assert_eq!(writer.len(), 1 + 2 + 4 + 8 + 2);
    assert_eq!(
        writer.into_inner(),
        vec![
            0xaa, 0x34, 0x12, 0x78, 0x56, 0x34, 0x12, 0xef, 0xcd, 0xab, 0x89, 0x67, 0x45, 0x23,
            0x01, 0xde, 0xad,
        ]
    );
}

#[test]
fn writer_pads_odd_length_messages_once() {
    let mut writer = Writer::new();
    writer.pad_even();
    assert_eq!(writer.len(), 0);

    writer.u8(0x01);
    writer.pad_even();
    assert_eq!(writer.into_inner(), vec![0x01, 0x00]);

    let mut writer = Writer::new();
    writer.bytes(&[0xaa, 0xbb]);
    writer.pad_even();
    assert_eq!(writer.len(), 2);
    writer.pad_even();
    assert_eq!(writer.into_inner(), vec![0xaa, 0xbb]);
}
