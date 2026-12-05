// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the TCP frame layer (`wire::frame`).
//!
//! A frame is an 8-byte little-endian header (`payload_len`, `message_type`)
//! followed by exactly `payload_len` body bytes on the wire, with the whole
//! frame rounded up to an 8-byte boundary. The decoder works on an accumulated
//! byte stream: it must deliver complete frames, keep partial frames buffered,
//! and refuse declared lengths above `MAX_FRAME_BODY` without allocating.

use lauterbach_trace32_mcp::wire::frame::{
    FRAME_HEADER, Frame, FrameBody, FrameDecoder, FrameError, MAX_FRAME_BODY,
};

fn header(payload_len: u32, message_type: u32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(FRAME_HEADER);
    bytes.extend_from_slice(&payload_len.to_le_bytes());
    bytes.extend_from_slice(&message_type.to_le_bytes());
    bytes
}

#[test]
fn frame_constants_match_the_wire_format() {
    assert_eq!(FRAME_HEADER, 8);
    assert_eq!(MAX_FRAME_BODY, 0x4100 - 8);
    assert_eq!(MAX_FRAME_BODY, 0x40f8);
    assert_eq!(MAX_FRAME_BODY, 16_632);
}

#[test]
fn encode_empty_request_body() {
    let frame = Frame {
        body: FrameBody::Request,
        data: Vec::new(),
    };
    assert_eq!(
        frame.encode().unwrap(),
        vec![0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00]
    );
}

#[test]
fn encode_twelve_byte_response_body_is_padded_to_24_bytes() {
    let body = vec![
        0x00, 0x2a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    let frame = Frame {
        body: FrameBody::Response,
        data: body.clone(),
    };
    let wire = frame.encode().unwrap();

    assert_eq!(wire.len(), 24, "8 + 12 rounds up to 24 bytes");
    assert_eq!(&wire[..4], &12u32.to_le_bytes());
    assert_eq!(&wire[4..8], &0x0011u32.to_le_bytes());
    assert_eq!(&wire[8..20], body.as_slice());
    assert_eq!(&wire[20..24], &[0, 0, 0, 0], "padding is zero-filled");
}

#[test]
fn encode_maps_every_frame_body_to_its_message_type() {
    let cases = [
        (FrameBody::Request, 0x0010u32),
        (FrameBody::Response, 0x0011),
        (FrameBody::Notify, 0x0012),
        (FrameBody::Other(0x0001), 0x0001),
        (FrameBody::Other(0x0002), 0x0002),
        (FrameBody::Other(0x0042), 0x0042),
    ];
    for (body, expected_type) in cases {
        let wire = Frame {
            body,
            data: Vec::new(),
        }
        .encode()
        .unwrap();
        assert_eq!(&wire[4..8], &expected_type.to_le_bytes(), "for {body:?}");
    }
}

#[test]
fn encode_rejects_bodies_above_the_limit() {
    let frame = Frame {
        body: FrameBody::Request,
        data: vec![0u8; MAX_FRAME_BODY + 1],
    };
    match frame.encode() {
        Err(FrameError::BodyTooLarge { length, max }) => {
            assert_eq!(length, MAX_FRAME_BODY + 1);
            assert_eq!(max, MAX_FRAME_BODY);
        }
        other => panic!("expected BodyTooLarge, got {other:?}"),
    }

    // The maximum body is legal and fills the whole 0x4100 wire block.
    let frame = Frame {
        body: FrameBody::Request,
        data: vec![0u8; MAX_FRAME_BODY],
    };
    let wire = frame.encode().unwrap();
    assert_eq!(wire.len(), 0x4100);
    assert_eq!(&wire[..4], &(MAX_FRAME_BODY as u32).to_le_bytes());
}

#[test]
fn decoder_returns_none_until_a_full_header_arrives() {
    let mut decoder = FrameDecoder::new();
    assert!(decoder.next().unwrap().is_none());

    let full_header = header(0, 0x0010);
    for byte in &full_header[..FRAME_HEADER - 1] {
        decoder.push(std::slice::from_ref(byte));
        assert!(
            decoder.next().unwrap().is_none(),
            "fewer than {FRAME_HEADER} header bytes cannot make a frame"
        );
    }

    decoder.push(&full_header[FRAME_HEADER - 1..]);
    let frame = decoder.next().unwrap().unwrap();
    assert_eq!(frame.body, FrameBody::Request);
    assert!(frame.data.is_empty());
    assert_eq!(decoder.buffered(), 0);
    assert!(decoder.next().unwrap().is_none());
}

#[test]
fn decoder_delivers_empty_body_frame() {
    let mut decoder = FrameDecoder::new();
    decoder.push(&header(0, 0x0010));
    assert_eq!(decoder.buffered(), FRAME_HEADER);

    let frame = decoder.next().unwrap().unwrap();
    assert_eq!(frame.body, FrameBody::Request);
    assert!(frame.data.is_empty());
    assert_eq!(decoder.buffered(), 0);
}

#[test]
fn decoder_slices_exactly_payload_len_and_discards_nonzero_padding() {
    let body = vec![
        0x00, 0x2a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    let mut wire = header(12, 0x0011);
    wire.extend_from_slice(&body);
    wire.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
    assert_eq!(wire.len(), 24);

    let mut decoder = FrameDecoder::new();
    decoder.push(&wire);
    let frame = decoder.next().unwrap().unwrap();

    assert_eq!(frame.body, FrameBody::Response);
    assert_eq!(frame.data, body);
    assert_eq!(decoder.buffered(), 0);
    assert!(decoder.next().unwrap().is_none());
}

#[test]
fn decoder_splits_two_back_to_back_frames() {
    // protocol-spec.md vector T3: a PING request followed by a response.
    let wire = [
        0x04, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x02, 0x73, 0x00, 0x01, 0x00, 0x00, 0x00,
        0x00, 0x03, 0x00, 0x00, 0x00, 0x11, 0x00, 0x00, 0x00, 0x00, 0x01, 0xaa, 0x00, 0x00, 0x00,
        0x00, 0x00,
    ];
    let mut decoder = FrameDecoder::new();
    decoder.push(&wire);

    let first = decoder.next().unwrap().unwrap();
    assert_eq!(first.body, FrameBody::Request);
    assert_eq!(first.data, vec![0x02, 0x73, 0x00, 0x01]);

    let second = decoder.next().unwrap().unwrap();
    assert_eq!(second.body, FrameBody::Response);
    assert_eq!(second.data, vec![0x00, 0x01, 0xaa]);

    assert_eq!(decoder.buffered(), 0);
    assert!(decoder.next().unwrap().is_none());
}

#[test]
fn decoder_reassembles_a_frame_split_across_three_pushes() {
    // protocol-spec.md vector T4: length readable before the frame is complete.
    let fragment_1 = [0x04, 0x00, 0x00, 0x00, 0x10];
    let fragment_2 = [0x00, 0x00, 0x00, 0x02, 0x73, 0x00];
    let fragment_3 = [0x01, 0x00, 0x00, 0x00, 0x00];

    let mut decoder = FrameDecoder::new();

    decoder.push(&fragment_1);
    assert_eq!(decoder.buffered(), 5);
    assert!(decoder.next().unwrap().is_none(), "header is incomplete");

    decoder.push(&fragment_2);
    assert_eq!(decoder.buffered(), 11);
    match decoder.next() {
        Err(FrameError::Truncated { needed, available }) => {
            assert_eq!(needed, 16, "align8(8 + 4) bytes are required");
            assert_eq!(available, 11);
        }
        other => panic!("expected Truncated, got {other:?}"),
    }
    assert_eq!(decoder.buffered(), 11, "a truncated read consumes nothing");

    decoder.push(&fragment_3);
    assert_eq!(decoder.buffered(), 16);
    let frame = decoder.next().unwrap().unwrap();
    assert_eq!(frame.body, FrameBody::Request);
    assert_eq!(frame.data, vec![0x02, 0x73, 0x00, 0x01]);
    assert_eq!(decoder.buffered(), 0);
}

#[test]
fn decoder_rejects_declared_length_0x4101_without_allocating() {
    let mut decoder = FrameDecoder::new();
    decoder.push(&header(0x4101, 0x0010));

    match decoder.next() {
        Err(FrameError::BodyTooLarge { length, max }) => {
            assert_eq!(length, 0x4101);
            assert_eq!(max, MAX_FRAME_BODY);
        }
        other => panic!("expected BodyTooLarge, got {other:?}"),
    }
    assert_eq!(decoder.buffered(), FRAME_HEADER);
}

#[test]
fn decoder_reports_truncated_for_declared_100_bytes_with_only_20_available() {
    let mut wire = header(100, 0x0010);
    wire.extend_from_slice(&[0u8; 12]);
    assert_eq!(wire.len(), 20);

    let mut decoder = FrameDecoder::new();
    decoder.push(&wire);
    match decoder.next() {
        Err(FrameError::Truncated { needed, available }) => {
            assert_eq!(needed, 112, "align8(8 + 100) bytes are required");
            assert_eq!(available, 20);
        }
        other => panic!("expected Truncated, got {other:?}"),
    }
    assert_eq!(decoder.buffered(), 20);
}

#[test]
fn decoder_completes_a_frame_after_reporting_truncation() {
    let mut wire = header(100, 0x0010);
    wire.extend_from_slice(&[0xab; 100]);
    wire.extend_from_slice(&[0u8; 4]);
    assert_eq!(wire.len(), 112);

    let mut decoder = FrameDecoder::new();
    decoder.push(&wire[..20]);
    assert!(matches!(decoder.next(), Err(FrameError::Truncated { .. })));

    decoder.push(&wire[20..]);
    let frame = decoder.next().unwrap().unwrap();
    assert_eq!(frame.body, FrameBody::Request);
    assert_eq!(frame.data, vec![0xab; 100]);
    assert_eq!(decoder.buffered(), 0);
}

#[test]
fn decoder_maps_unknown_message_types_to_other() {
    let mut decoder = FrameDecoder::new();
    decoder.push(&header(0, 0x0042));
    let frame = decoder.next().unwrap().unwrap();
    assert_eq!(frame.body, FrameBody::Other(0x0042));

    let mut decoder = FrameDecoder::new();
    decoder.push(&header(0, 0x0002));
    let frame = decoder.next().unwrap().unwrap();
    assert_eq!(frame.body, FrameBody::Other(0x0002));
}

#[test]
fn decoder_rejects_message_type_zero_as_invalid() {
    // protocol-spec.md §1.2 step 4 / §1.3: type < 1 is a protocol error.
    let mut decoder = FrameDecoder::new();
    decoder.push(&header(0, 0x0000));

    match decoder.next() {
        Err(FrameError::InvalidType { value }) => assert_eq!(value, 0),
        other => panic!("expected InvalidType, got {other:?}"),
    }
    assert_eq!(
        decoder.buffered(),
        FRAME_HEADER,
        "a fatal type error consumes nothing"
    );
}

#[test]
fn decoder_preserves_unknown_types_of_at_least_one() {
    let mut decoder = FrameDecoder::new();
    decoder.push(&header(0, 0x0003));
    let frame = decoder.next().unwrap().unwrap();
    assert_eq!(frame.body, FrameBody::Other(3));
}

#[test]
fn decoder_round_trips_an_encoded_frame() {
    let original = Frame {
        body: FrameBody::Notify,
        data: vec![0x01, 0x02, 0x03],
    };
    let wire = original.encode().unwrap();
    assert_eq!(wire.len(), 16, "8 + 3 rounds up to 16");

    let mut decoder = FrameDecoder::new();
    for chunk in wire.chunks(3) {
        decoder.push(chunk);
    }
    assert_eq!(decoder.next().unwrap().unwrap(), original);
    assert_eq!(decoder.buffered(), 0);
}
