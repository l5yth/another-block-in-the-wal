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

//! Unit tests for the error messages.

use super::{Error, OpenError};
use crate::codec::{FrameError, HeaderError};
use std::io;

/// Every open error explains itself.
#[test]
fn open_errors_display() {
    let messages = [
        OpenError::Io(io::Error::other("disk gone")).to_string(),
        OpenError::Header(HeaderError::Version(2)).to_string(),
        OpenError::Frontier {
            frontier: 900,
            len: 100,
        }
        .to_string(),
        OpenError::Corrupt {
            offset: 56,
            fault: FrameError::Crc,
        }
        .to_string(),
    ];
    assert_eq!(
        messages,
        [
            "I/O error: disk gone",
            "cannot open the log: unknown log format version 2",
            "frontier 900 lies outside the frames of 100 bytes",
            "synced frame at offset 56 changed: frame CRC does not verify",
        ]
    );
}

/// Every log error explains itself.
#[test]
fn log_errors_display() {
    let messages = [
        Error::Io(io::Error::other("disk gone")).to_string(),
        Error::Poisoned.to_string(),
        Error::TooLarge { len: 65, max: 64 }.to_string(),
        Error::Full.to_string(),
        Error::Corrupt {
            offset: 81,
            fault: FrameError::Crc,
        }
        .to_string(),
    ];
    assert_eq!(
        messages,
        [
            "I/O error: disk gone",
            "the log is poisoned by an earlier I/O error",
            "payload of 65 bytes exceeds 64",
            "the log has no index left",
            "frame at offset 81 changed: frame CRC does not verify",
        ]
    );
}
