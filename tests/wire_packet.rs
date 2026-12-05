// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the RCL request/response envelopes (`wire::packet`).
//!
//! Requests have four wire forms:
//!
//! * `Compact`: `[len:u8][command][option][id][payload...]` with
//!   `len = 2 + payload.len()`;
//! * `CompactLen`: the same layout, with the caller supplying the `len` byte
//!   (object subcommands and `T32_WriteMemory` use command-specific values);
//! * `Long16`: `[0x00][command][option][id][len:u16 LE][payload...]` with
//!   `len = 4 + payload.len()`;
//! * `Raw`: `[0x00][command][option][id][payload...]` with no generic length.
//!
//! Every form is padded to an even byte count, and the padding is not counted
//! by any length field. Responses are `[status:u8][id:u8][payload...]`; the
//! boundary comes from the TCP frame, and `status == 0xfe` is a keepalive that
//! is decoded as-is for the transport to drop.

use lauterbach_trace32_mcp::wire::packet::{PacketError, Request, RequestFormat, Response};

#[test]
fn compact_request_encodes_exact_bytes() {
    let request = Request {
        command: 0x74,
        option: 0x10,
        id: 7,
        payload: vec![1, 2],
    };
    assert_eq!(
        request.encode(RequestFormat::Compact).unwrap(),
        vec![0x04, 0x74, 0x10, 0x07, 0x01, 0x02]
    );
}

#[test]
fn compact_request_with_empty_payload() {
    let request = Request {
        command: 0x73,
        option: 0x00,
        id: 0x2a,
        payload: Vec::new(),
    };
    assert_eq!(
        request.encode(RequestFormat::Compact).unwrap(),
        vec![0x02, 0x73, 0x00, 0x2a]
    );
}

#[test]
fn compact_request_pads_odd_payload_with_one_zero() {
    let request = Request {
        command: 0x70,
        option: 0x00,
        id: 0x2d,
        payload: vec![0xaa, 0xbb, 0xcc],
    };
    assert_eq!(
        request.encode(RequestFormat::Compact).unwrap(),
        vec![0x05, 0x70, 0x00, 0x2d, 0xaa, 0xbb, 0xcc, 0x00]
    );
}

#[test]
fn compact_request_length_boundary_is_payload_len_0xfd() {
    // len = 2 + payload.len() must fit a u8: payload 0xfc -> len 0xfe.
    let request = Request {
        command: 0x70,
        option: 0x00,
        id: 0x01,
        payload: vec![0x5a; 0xfc],
    };
    let wire = request.encode(RequestFormat::Compact).unwrap();
    assert_eq!(wire[0], 0xfe);
    assert_eq!(wire.len(), 4 + 0xfc, "even total, no padding");
    assert_eq!(wire[wire.len() - 1], 0x5a);

    // payload 0xfd -> len 0xff is still legal; the odd total gets padded.
    let request = Request {
        command: 0x70,
        option: 0x00,
        id: 0x01,
        payload: vec![0x5a; 0xfd],
    };
    let wire = request.encode(RequestFormat::Compact).unwrap();
    assert_eq!(wire[0], 0xff);
    assert_eq!(wire.len(), 4 + 0xfd + 1);
    assert_eq!(wire[wire.len() - 1], 0x00);

    // payload 0xfe -> len 0x100 does not fit.
    let request = Request {
        command: 0x70,
        option: 0x00,
        id: 0x01,
        payload: vec![0x5a; 0xfe],
    };
    match request.encode(RequestFormat::Compact) {
        Err(PacketError::CompactTooLong { length }) => assert_eq!(length, 0x100),
        other => panic!("expected CompactTooLong, got {other:?}"),
    }
}

#[test]
fn compact_len_request_writes_the_caller_length_and_pads_an_odd_total() {
    // `T32_WriteMemory`-style fixed length 10 with a payload that makes the
    // total (4 + 11 = 15) odd: the length byte stays 10 and one pad byte is
    // appended, never counted by the length field.
    let request = Request {
        command: 0x74,
        option: 0x31,
        id: 0x07,
        payload: vec![0xaa; 11],
    };
    let wire = request.encode(RequestFormat::CompactLen(10)).unwrap();
    assert_eq!(wire.len(), 16, "odd total is padded to even");
    assert_eq!(wire[0], 10, "caller length is not the padded total");
    assert_eq!(&wire[1..4], &[0x74, 0x31, 0x07]);
    assert_eq!(&wire[4..15], &[0xaa; 11]);
    assert_eq!(wire[15], 0x00, "padding byte");
}

#[test]
fn compact_len_encodes_the_write_memory_shape() {
    // protocol-spec §2.1: the length is fixed at 10 (cmd + sub + the eight
    // fixed address/access/size bytes); the trailing data is not counted.
    let mut payload = vec![
        0x00, 0x10, 0x00, 0x00, // address 0x00001000
        0x00, // access class D
        0x00, // reserved
        0x10, 0x00, // size 16
    ];
    payload.extend_from_slice(&[0x11; 16]);

    let request = Request {
        command: 0x74,
        option: 0x31,
        id: 0x2c,
        payload,
    };
    let wire = request.encode(RequestFormat::CompactLen(10)).unwrap();
    assert_eq!(
        &wire[..12],
        &[
            0x0a, 0x74, 0x31, 0x2c, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00
        ]
    );
    assert_eq!(wire.len(), 4 + 24, "even total needs no padding");
    assert_eq!(&wire[12..], &[0x11; 16]);
}

#[test]
fn long16_request_encodes_exact_bytes() {
    // T32_Cmd-style request: command 0x72, option 0x02.
    let request = Request {
        command: 0x72,
        option: 0x02,
        id: 0x2a,
        payload: b"print 1\0".to_vec(),
    };
    assert_eq!(
        request.encode(RequestFormat::Long16).unwrap(),
        vec![
            0x00, 0x72, 0x02, 0x2a, 0x0c, 0x00, b'p', b'r', b'i', b'n', b't', b' ', b'1', 0x00,
        ]
    );
}

#[test]
fn long16_request_with_empty_payload() {
    let request = Request {
        command: 0x70,
        option: 0x00,
        id: 0x2d,
        payload: Vec::new(),
    };
    assert_eq!(
        request.encode(RequestFormat::Long16).unwrap(),
        vec![0x00, 0x70, 0x00, 0x2d, 0x04, 0x00]
    );
}

#[test]
fn long16_request_pads_odd_total_to_even() {
    let request = Request {
        command: 0x72,
        option: 0x02,
        id: 0x05,
        payload: vec![0xaa, 0xbb, 0xcc],
    };
    let wire = request.encode(RequestFormat::Long16).unwrap();
    assert_eq!(
        wire,
        vec![0x00, 0x72, 0x02, 0x05, 0x07, 0x00, 0xaa, 0xbb, 0xcc, 0x00]
    );
}

#[test]
fn long16_request_length_boundary_is_u16() {
    // len = 4 + payload.len(); 0xfffb fits exactly in 0xffff.
    let request = Request {
        command: 0x72,
        option: 0x02,
        id: 0x01,
        payload: vec![0x11; 0xfffb],
    };
    let wire = request.encode(RequestFormat::Long16).unwrap();
    assert_eq!(&wire[4..6], &[0xff, 0xff]);
    assert_eq!(wire.len(), 6 + 0xfffb + 1, "odd total is padded");

    // 0xfffc payloads produce len 0x10000, which does not fit.
    let request = Request {
        command: 0x72,
        option: 0x02,
        id: 0x01,
        payload: vec![0x11; 0xfffc],
    };
    match request.encode(RequestFormat::Long16) {
        Err(PacketError::Long16TooLong { length }) => assert_eq!(length, 0x10000),
        other => panic!("expected Long16TooLong, got {other:?}"),
    }
}

#[test]
fn raw_request_encodes_exact_bytes_without_length_field() {
    // T32_WriteMemoryEx-style request: command 0x74, option 0x33.
    let request = Request {
        command: 0x74,
        option: 0x33,
        id: 0x11,
        payload: vec![0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00],
    };
    assert_eq!(
        request.encode(RequestFormat::Raw).unwrap(),
        vec![
            0x00, 0x74, 0x33, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00,
        ]
    );
}

#[test]
fn raw_request_with_even_total_is_not_padded() {
    let request = Request {
        command: 0x74,
        option: 0x33,
        id: 0x11,
        payload: vec![0xaa; 4],
    };
    assert_eq!(
        request.encode(RequestFormat::Raw).unwrap(),
        vec![0x00, 0x74, 0x33, 0x11, 0xaa, 0xaa, 0xaa, 0xaa]
    );
}

#[test]
fn response_decodes_status_id_and_payload() {
    let response = Response::decode(&[0x00, 0x2a, 0x01, 0x00, 0x00, 0x00]).unwrap();
    assert_eq!(
        response,
        Response {
            status: 0x00,
            id: 0x2a,
            payload: vec![0x01, 0x00, 0x00, 0x00],
        }
    );
}

#[test]
fn response_decode_preserves_error_status_and_empty_payload() {
    let response = Response::decode(&[0x06, 0x07]).unwrap();
    assert_eq!(
        response,
        Response {
            status: 0x06,
            id: 0x07,
            payload: Vec::new(),
        }
    );
}

#[test]
fn response_decode_preserves_keepalive_status_0xfe() {
    let response = Response::decode(&[0xfe, 0x00, 0xaa]).unwrap();
    assert_eq!(
        response,
        Response {
            status: 0xfe,
            id: 0x00,
            payload: vec![0xaa],
        }
    );
}

#[test]
fn response_decode_reports_truncation() {
    match Response::decode(&[]) {
        Err(PacketError::Truncated { needed, available }) => {
            assert_eq!((needed, available), (2, 0));
        }
        other => panic!("expected Truncated, got {other:?}"),
    }

    match Response::decode(&[0x00]) {
        Err(PacketError::Truncated { needed, available }) => {
            assert_eq!((needed, available), (2, 1));
        }
        other => panic!("expected Truncated, got {other:?}"),
    }
}

#[test]
fn truncated_packet_error_message_reports_needed_and_available() {
    let message = Response::decode(&[0x00]).unwrap_err().to_string();
    assert!(message.contains("needed 2"), "message was {message:?}");
    assert!(message.contains("1 available"), "message was {message:?}");
}
