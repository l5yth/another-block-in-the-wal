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

//! Why a log does not open, and why a call on an open log fails.

use crate::codec::{FrameError, HeaderError};
use std::{fmt, io};

/// Why [`Log::open`](crate::Log::open) fails.
#[derive(Debug)]
pub enum OpenError {
    /// An I/O error of the storage.
    Io(io::Error),
    /// The header does not verify although the storage is longer than a
    /// header, or it names another version or a nonzero reserved field.
    Header(HeaderError),
    /// The newest frontier slot names a frontier outside the frames: bytes
    /// that a sync covered have changed.
    Frontier {
        /// The frontier the slot names.
        frontier: u64,
        /// Length of the storage.
        len: u64,
    },
    /// A frame below the durable frontier does not verify: bytes that a sync
    /// covered have changed. Nothing is cut.
    Corrupt {
        /// Offset of the frame.
        offset: u64,
        /// What does not verify.
        fault: FrameError,
    },
}

/// Why a call on an open [`Log`](crate::Log) fails.
#[derive(Debug)]
pub enum Error {
    /// An I/O error of the storage. It poisons the log.
    Io(io::Error),
    /// An earlier I/O error poisoned the log. Only opening it again recovers,
    /// because a failed sync cannot be retried safely.
    Poisoned,
    /// A payload longer than the cap.
    TooLarge {
        /// Length of the payload.
        len: usize,
        /// The cap, [`Options::max_payload`](crate::Options::max_payload).
        max: u32,
    },
    /// The index after the next record would not fit in a `u64`.
    Full,
    /// A stored frame no longer verifies.
    Corrupt {
        /// Offset of the frame.
        offset: u64,
        /// What does not verify.
        fault: FrameError,
    },
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "I/O error: {error}"),
            Self::Header(error) => write!(f, "cannot open the log: {error}"),
            Self::Frontier { frontier, len } => {
                write!(
                    f,
                    "frontier {frontier} lies outside the frames of {len} bytes"
                )
            }
            Self::Corrupt { offset, fault } => {
                write!(f, "synced frame at offset {offset} changed: {fault}")
            }
        }
    }
}

impl std::error::Error for OpenError {}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "I/O error: {error}"),
            Self::Poisoned => f.write_str("the log is poisoned by an earlier I/O error"),
            Self::TooLarge { len, max } => write!(f, "payload of {len} bytes exceeds {max}"),
            Self::Full => f.write_str("the log has no index left"),
            Self::Corrupt { offset, fault } => {
                write!(f, "frame at offset {offset} changed: {fault}")
            }
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests;
