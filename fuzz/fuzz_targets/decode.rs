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

//! Fuzz target `decode`: arbitrary bytes into the frame and header decoders.
//!
//! Checks invariant I6: decoding never panics and never accepts a payload
//! above the cap, and every accepted frame or header re-encodes to the bytes
//! it was decoded from.

#![no_main]

use another_block_in_the_wal::codec::{HEADER_LEN, Header, MARKER_LEN, decode_frame, encode_frame};
use arbitrary::Unstructured;
use libfuzzer_sys::fuzz_target;

/// Payload cap of the harness, 4 KiB, so the allocation limit has meaning.
const MAX_PAYLOAD: u32 = 4096;

fuzz_target!(|data: &[u8]| {
    let mut input = Unstructured::new(data);
    let prev_crc: u32 = input.arbitrary().unwrap_or_default();
    let index: u64 = input.arbitrary().unwrap_or_default();
    let bytes = input.take_rest();

    if let Ok(frame) = decode_frame(bytes, prev_crc, index, MAX_PAYLOAD) {
        assert!(frame.payload.len() <= MAX_PAYLOAD.max(MARKER_LEN) as usize);
        let mut again = Vec::new();
        encode_frame(
            &mut again,
            prev_crc,
            frame.head.kind,
            frame.head.index,
            frame.payload,
            MAX_PAYLOAD,
        )
        .expect("an accepted frame encodes");
        assert_eq!(
            bytes.get(..again.len()),
            Some(again.as_slice()),
            "an accepted frame re-encodes to its own bytes"
        );
    }

    if let Some((head, _)) = bytes.split_first_chunk::<HEADER_LEN>()
        && let Ok(header) = Header::decode(*head)
    {
        assert_eq!(header.encode(), head.as_slice());
    }
});
