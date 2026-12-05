// SPDX-FileCopyrightText: 2026-2027 Afri Blanck (@l5yth)
// SPDX-License-Identifier: Apache-2.0
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Unit tests for the codec: byte vectors, rejections, and invariant I6.
//!
//! The vectors were computed by a second CRC32C implementation, written in
//! Python without the `crc32c` crate, for a log with base index 7: its
//! header, then the first open marker (epoch 1), then one data frame.

#![allow(clippy::arithmetic_side_effects)]

use super::{
    FRAME_HEAD_LEN, Frame, FrameError, FrameHead, HEADER_LEN, Header, HeaderError, Kind,
    MARKER_LEN, SLOT_LEN, Slot, decode_frame, encode_frame,
};
use proptest::collection::vec;
use proptest::prelude::*;

/// Payload cap of every test.
const CAP: u32 = 64;

/// Header of a log with base index 7.
const HEADER: [u8; HEADER_LEN] = [
    0x42, 0x4c, 0x4f, 0x43, 0x4b, 0x57, 0x41, 0x4c, 0x01, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x6f, 0x3a, 0xa6, 0x8a,
];
/// CRC of [`HEADER`].
const HEADER_CRC: u32 = 0x8aa6_3a6f;
/// Open marker with epoch 1 and next index 7, chained to [`HEADER`].
const MARKER: [u8; 25] = [
    0x02, 0x08, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1d, 0x24, 0xe7,
    0x91, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];
/// CRC of [`MARKER`].
const MARKER_CRC: u32 = 0x91e7_241d;
/// Data frame with index 7 and payload `blk`, chained to [`MARKER`].
const DATA: [u8; 20] = [
    0x01, 0x03, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x07, 0x32, 0xc3,
    0x19, 0x62, 0x6c, 0x6b,
];
/// CRC of [`DATA`].
const DATA_CRC: u32 = 0x19c3_3207;

/// A header with a valid CRC over any version and reserved value.
fn header_with(version: u16, reserved: u16) -> [u8; HEADER_LEN] {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"BLOCKWAL");
    bytes.extend_from_slice(&version.to_le_bytes());
    bytes.extend_from_slice(&reserved.to_le_bytes());
    bytes.extend_from_slice(&7_u64.to_le_bytes());
    let crc = crc32c::crc32c(&bytes);
    bytes.extend_from_slice(&crc.to_le_bytes());
    bytes.try_into().unwrap()
}

/// A frame head with any kind byte and length, index 7 and CRC 0.
fn head(kind: u8, len: u32) -> Vec<u8> {
    let mut bytes = vec![kind];
    bytes.extend_from_slice(&len.to_le_bytes());
    bytes.extend_from_slice(&7_u64.to_le_bytes());
    bytes.extend_from_slice(&0_u32.to_le_bytes());
    bytes
}

/// The crate computes CRC32C: the standard check value of `123456789`.
#[test]
fn crc32c_check_value() {
    assert_eq!(crc32c::crc32c(b"123456789"), 0xE306_9283);
}

/// The header encodes to the vector, and the vector decodes back.
#[test]
fn vector_header() {
    let header = Header { base_index: 7 };
    assert_eq!(header.encode(), HEADER);
    assert_eq!(header.crc(), HEADER_CRC);
    assert_eq!(Header::decode(HEADER), Ok(header));
}

/// The first open marker encodes to the vector and decodes behind the header.
#[test]
fn vector_marker_frame() {
    let mut out = Vec::new();
    let epoch = 1_u64.to_le_bytes();
    let crc = encode_frame(&mut out, HEADER_CRC, Kind::Marker, 7, &epoch, CAP).unwrap();
    assert_eq!(out, MARKER);
    assert_eq!(crc, MARKER_CRC);
    let frame = decode_frame(&MARKER, HEADER_CRC, 7, CAP).unwrap();
    assert_eq!(frame.head.kind, Kind::Marker);
    assert_eq!(frame.payload, epoch);
    assert_eq!(frame.head.frame_len(), 25);
}

/// A data frame encodes to the vector and decodes behind the marker.
#[test]
fn vector_data_frame() {
    let mut out = Vec::new();
    let crc = encode_frame(&mut out, MARKER_CRC, Kind::Data, 7, b"blk", CAP).unwrap();
    assert_eq!(out, DATA);
    assert_eq!(crc, DATA_CRC);
    let frame = decode_frame(&DATA, MARKER_CRC, 7, CAP).unwrap();
    assert_eq!(
        frame,
        Frame {
            head: FrameHead {
                kind: Kind::Data,
                len: 3,
                index: 7,
                crc: DATA_CRC,
            },
            payload: b"blk",
        }
    );
}

/// The first frontier slot of a fresh log: frontier 81 (header, slots, one
/// marker), sequence 1, and its CRC.
#[test]
fn vector_frontier_slot() {
    let bytes: [u8; SLOT_LEN] = [
        0x51, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x8a, 0x73, 0xda,
        0xba,
    ];
    let slot = Slot {
        frontier: 81,
        seq: 1,
    };
    assert_eq!(slot.encode(), bytes);
    assert_eq!(Slot::decode(bytes), Some(slot));
}

/// A slot that was never written, or has one changed byte, does not decode.
#[test]
fn slot_rejects_damage() {
    assert_eq!(Slot::decode([0; SLOT_LEN]), None);
    let mut bytes: [u8; SLOT_LEN] = Slot {
        frontier: 81,
        seq: 1,
    }
    .encode()
    .try_into()
    .unwrap();
    bytes[3] ^= 0x10;
    assert_eq!(Slot::decode(bytes), None);
}

/// The newer of two neighbouring slots wins, also across the wrap of the
/// sequence number.
#[test]
fn slot_newer_than_wraps() {
    let slot = |seq| Slot { frontier: 81, seq };
    assert!(slot(2).newer_than(&slot(1)));
    assert!(!slot(1).newer_than(&slot(2)));
    assert!(!slot(1).newer_than(&slot(1)));
    assert!(slot(0).newer_than(&slot(u32::MAX)));
    assert!(!slot(u32::MAX).newer_than(&slot(0)));
}

/// Another magic is not a header of this format.
#[test]
fn header_bad_magic_is_invalid() {
    let mut bytes = HEADER;
    bytes[0] = b'b';
    assert_eq!(Header::decode(bytes), Err(HeaderError::Invalid));
}

/// One changed CRC bit invalidates the header.
#[test]
fn header_bad_crc_is_invalid() {
    let mut bytes = HEADER;
    bytes[23] ^= 1;
    assert_eq!(Header::decode(bytes), Err(HeaderError::Invalid));
}

/// A header torn after its version byte reads as invalid, not as version 1
/// or another version.
#[test]
fn header_torn_is_invalid() {
    let mut bytes = [0; HEADER_LEN];
    bytes[..9].copy_from_slice(&HEADER[..9]);
    assert_eq!(Header::decode(bytes), Err(HeaderError::Invalid));
}

/// A verified header of version 2 reports its version.
#[test]
fn header_unknown_version_is_reported() {
    assert_eq!(
        Header::decode(header_with(2, 0)),
        Err(HeaderError::Version(2))
    );
    assert_eq!(
        Header::decode(header_with(2, 9)),
        Err(HeaderError::Version(2))
    );
}

/// A verified version-1 header with a nonzero reserved field is rejected.
#[test]
fn header_nonzero_reserved_is_reported() {
    assert_eq!(
        Header::decode(header_with(1, 5)),
        Err(HeaderError::Reserved(5))
    );
}

/// Kind 0 never parses, so zero-filled bytes are never a frame.
#[test]
fn kind_zero_rejected() {
    let mut bytes = DATA;
    bytes[0] = 0;
    assert_eq!(
        decode_frame(&bytes, MARKER_CRC, 7, CAP),
        Err(FrameError::Kind(0))
    );
    assert_eq!(
        decode_frame(&[0; 64], MARKER_CRC, 7, CAP),
        Err(FrameError::Kind(0))
    );
}

/// A kind byte other than 1 or 2 is rejected.
#[test]
fn unknown_kind_rejected() {
    let mut bytes = DATA;
    bytes[0] = 3;
    assert_eq!(
        decode_frame(&bytes, MARKER_CRC, 7, CAP),
        Err(FrameError::Kind(3))
    );
}

/// A head claiming more than the cap is rejected from the head alone: the
/// buffer holds no payload, and the error is not `Truncated`.
#[test]
fn data_over_cap_rejected_from_head_alone() {
    let bytes = head(1, CAP + 1);
    assert_eq!(
        decode_frame(&bytes, MARKER_CRC, 7, CAP),
        Err(FrameError::TooLong(CAP + 1))
    );
    assert_eq!(
        decode_frame(&head(1, u32::MAX), MARKER_CRC, 7, CAP),
        Err(FrameError::TooLong(u32::MAX))
    );
}

/// A marker is exactly eight bytes long, whatever the cap.
#[test]
fn marker_len_other_than_8_rejected() {
    assert_eq!(
        decode_frame(&head(2, 7), HEADER_CRC, 7, CAP),
        Err(FrameError::MarkerLen(7))
    );
    assert_eq!(
        decode_frame(&head(2, 9), HEADER_CRC, 7, u32::MAX),
        Err(FrameError::MarkerLen(9))
    );
}

/// The encoder refuses what the decoder would refuse, and leaves `out` alone.
#[test]
fn encode_rejects_bad_lengths() {
    let mut out = vec![9];
    assert_eq!(
        encode_frame(&mut out, 0, Kind::Marker, 7, &[0; 3], CAP),
        Err(FrameError::MarkerLen(3))
    );
    assert_eq!(
        encode_frame(&mut out, 0, Kind::Data, 7, &[0; 65], CAP),
        Err(FrameError::TooLong(65))
    );
    assert_eq!(out, [9]);
}

/// A frame at another index than the expected one is rejected.
#[test]
fn index_mismatch_rejected() {
    assert_eq!(
        decode_frame(&DATA, MARKER_CRC, 8, CAP),
        Err(FrameError::Index {
            expected: 8,
            found: 7
        })
    );
}

/// The CRC is chained: the data frame verifies behind the marker only, not
/// behind the header it would follow if the marker were missing.
#[test]
fn crc_chain_rejects_other_predecessor() {
    assert_eq!(
        decode_frame(&DATA, HEADER_CRC, 7, CAP),
        Err(FrameError::Crc)
    );
}

/// A buffer ending inside the head or inside the payload is truncated.
#[test]
fn truncated_head_and_payload_rejected() {
    assert_eq!(
        decode_frame(&DATA[..FRAME_HEAD_LEN - 1], MARKER_CRC, 7, CAP),
        Err(FrameError::Truncated)
    );
    assert_eq!(
        decode_frame(&DATA[..DATA.len() - 1], MARKER_CRC, 7, CAP),
        Err(FrameError::Truncated)
    );
}

/// Every error explains itself.
#[test]
fn errors_display() {
    let messages = [
        HeaderError::Invalid.to_string(),
        HeaderError::Version(2).to_string(),
        HeaderError::Reserved(5).to_string(),
        FrameError::Truncated.to_string(),
        FrameError::Kind(0).to_string(),
        FrameError::MarkerLen(7).to_string(),
        FrameError::TooLong(65).to_string(),
        FrameError::Index {
            expected: 8,
            found: 7,
        }
        .to_string(),
        FrameError::Crc.to_string(),
    ];
    assert_eq!(
        messages,
        [
            "invalid log header",
            "unknown log format version 2",
            "reserved header field is 5, not 0",
            "frame ends early",
            "unknown frame kind 0",
            "open marker of 7 bytes",
            "payload of 65 bytes exceeds the cap",
            "frame index 7, expected 8",
            "frame CRC does not verify",
        ]
    );
}

/// A frame to encode: predecessor CRC, kind, index, and a payload that fits
/// the kind and [`CAP`].
fn frame_input() -> impl Strategy<Value = (u32, Kind, u64, Vec<u8>)> {
    let payload = prop_oneof![
        vec(any::<u8>(), 0..=CAP as usize).prop_map(|payload| (Kind::Data, payload)),
        any::<u64>().prop_map(|epoch| (Kind::Marker, epoch.to_le_bytes().to_vec())),
    ];
    (any::<u32>(), payload, any::<u64>())
        .prop_map(|(prev, (kind, payload), index)| (prev, kind, index, payload))
}

proptest! {
    /// I6: an encoded frame decodes to its own head and payload, whatever
    /// bytes follow it.
    #[test]
    fn i6_round_trip((prev, kind, index, payload) in frame_input(), tail in vec(any::<u8>(), 0..32)) {
        let mut buf = Vec::new();
        let crc = encode_frame(&mut buf, prev, kind, index, &payload, CAP).unwrap();
        let frame_len = buf.len() as u64;
        buf.extend_from_slice(&tail);
        let frame = decode_frame(&buf, prev, index, CAP).unwrap();
        let len = payload.len() as u32;
        prop_assert_eq!(frame.head, FrameHead { kind, len, index, crc });
        prop_assert_eq!(frame.payload, &payload[..]);
        prop_assert_eq!(frame.head.frame_len(), frame_len);
    }

    /// I6: arbitrary bytes never panic the decoders, and no accepted payload
    /// is longer than the cap allows.
    #[test]
    fn i6_arbitrary_bytes(buf in vec(any::<u8>(), 0..128), prev: u32, index: u64, cap in 0..=CAP) {
        if let Ok(frame) = decode_frame(&buf, prev, index, cap) {
            prop_assert!(frame.payload.len() <= cap.max(MARKER_LEN) as usize);
        }
        if let Some((bytes, _)) = buf.split_first_chunk::<FRAME_HEAD_LEN>() {
            let _ = FrameHead::decode(*bytes, cap);
        }
        if let Some((bytes, _)) = buf.split_first_chunk::<HEADER_LEN>() {
            let _ = Header::decode(*bytes);
        }
    }

    /// I6: a frame accepted from bytes re-encodes to exactly those bytes, and
    /// a frame with one changed byte is never accepted. (A changed length
    /// byte makes the CRC compare two messages of different length, where a
    /// collision has probability 2^-32.)
    #[test]
    fn i6_accepted_reencodes(
        (prev, kind, index, payload) in frame_input(),
        change in proptest::option::of((any::<prop::sample::Index>(), 1..=255_u8)),
        tail in vec(any::<u8>(), 0..16),
    ) {
        let mut buf = Vec::new();
        encode_frame(&mut buf, prev, kind, index, &payload, CAP).unwrap();
        let frame_len = buf.len();
        buf.extend_from_slice(&tail);
        if let Some((at, xor)) = change {
            buf[at.index(frame_len)] ^= xor;
        }
        match decode_frame(&buf, prev, index, CAP) {
            Ok(frame) => {
                prop_assert!(change.is_none(), "a frame with a changed byte was accepted");
                let mut again = Vec::new();
                encode_frame(&mut again, prev, frame.head.kind, frame.head.index, frame.payload, CAP)
                    .unwrap();
                prop_assert_eq!(&again[..], &buf[..frame_len]);
            }
            Err(_) => prop_assert!(change.is_some()),
        }
    }

    /// Every header round-trips through its 24 bytes.
    #[test]
    fn header_round_trip(base_index: u64) {
        let header = Header { base_index };
        let bytes: [u8; HEADER_LEN] = header.encode().try_into().unwrap();
        prop_assert_eq!(Header::decode(bytes), Ok(header));
    }
}
