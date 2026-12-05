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

//! The on-disk format: a header followed by chained frames.
//!
//! ```text
//! file   := header slot slot frame*
//! header := magic[8] version:u16 reserved:u16 base_index:u64 header_crc:u32
//! slot   := frontier:u64 seq:u32 slot_crc:u32
//! frame  := kind:u8 len:u32 index:u64 crc:u32 payload[len]
//! crc    := CRC32C(prev_crc || kind || len || index || payload)
//! ```
//!
//! Integers are little-endian. The first frame chains to `header_crc`, every
//! later frame to the CRC of the frame before it, so a frame verifies only
//! behind the predecessor it was written after. Every format version keeps
//! magic, version, reserved, base index and header CRC at these offsets, so a
//! header of an unknown version still verifies and is reported as such.
//!
//! The two slots hold the durable frontier: how far the log was synced when
//! the slot was written. A flush overwrites the older slot, so a torn slot
//! always leaves the other one.
//!
//! Nothing here does I/O, and decoding allocates nothing.

use std::fmt;

/// First eight bytes of every log.
pub const MAGIC: [u8; 8] = *b"BLOCKWAL";
/// The format version this crate writes and reads.
pub const VERSION: u16 = 1;
/// Size of the header in bytes.
pub const HEADER_LEN: usize = 24;
/// Size of a frame head, the bytes before the payload.
pub const FRAME_HEAD_LEN: usize = 17;
/// Payload length of an open marker: its epoch as a `u64`.
pub const MARKER_LEN: u32 = 8;
/// Size of a frontier slot in bytes.
pub const SLOT_LEN: usize = 16;
/// Offsets of the two frontier slots, right after the header.
pub const SLOT_OFFSETS: [u64; 2] = [24, 40];
/// Offset of the first frame, after the header and the two slots.
pub const FRAMES_START: u64 = 56;

/// A frontier slot: how far the log was durable when the slot was written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    /// Length of the log that a successful sync covered.
    pub frontier: u64,
    /// Sequence number of the write. Of two valid slots the newer one counts.
    pub seq: u32,
}

impl Slot {
    /// The slot as stored: frontier, sequence, and the CRC32C of those 12
    /// bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(SLOT_LEN);
        out.extend_from_slice(&self.frontier.to_le_bytes());
        out.extend_from_slice(&self.seq.to_le_bytes());
        let crc = crc32c::crc32c(&out);
        out.extend_from_slice(&crc.to_le_bytes());
        out
    }

    /// Decodes a stored slot: `None` when its CRC does not verify, because
    /// the slot is torn, was never written, or was damaged.
    pub fn decode(bytes: [u8; SLOT_LEN]) -> Option<Self> {
        let [
            f0,
            f1,
            f2,
            f3,
            f4,
            f5,
            f6,
            f7,
            s0,
            s1,
            s2,
            s3,
            c0,
            c1,
            c2,
            c3,
        ] = bytes;
        let body = [f0, f1, f2, f3, f4, f5, f6, f7, s0, s1, s2, s3];
        let slot = Self {
            frontier: u64::from_le_bytes([f0, f1, f2, f3, f4, f5, f6, f7]),
            seq: u32::from_le_bytes([s0, s1, s2, s3]),
        };
        (crc32c::crc32c(&body) == u32::from_le_bytes([c0, c1, c2, c3])).then_some(slot)
    }

    /// Whether this slot was written after `other`. Sequence numbers compare
    /// in serial-number arithmetic, so the order survives the wrap after
    /// `u32::MAX`: the two slots only ever hold neighbouring numbers.
    pub fn newer_than(&self, other: &Self) -> bool {
        self.seq.wrapping_sub(other.seq).cast_signed() > 0
    }
}

/// What a frame carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// One record of the log.
    Data = 1,
    /// An open marker. Every open writes one; it carries the epoch of that
    /// run as its payload and the next data index, and consumes no index.
    Marker = 2,
}

impl Kind {
    /// The kind a stored byte names. Zero names none, so a zero-filled
    /// region never parses.
    fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::Data),
            2 => Some(Self::Marker),
            _ => None,
        }
    }
}

/// The log header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// Index of the first data record.
    pub base_index: u64,
}

/// Why header bytes do not decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderError {
    /// The magic or the CRC does not verify: the header is torn, was never
    /// written, or belongs to another program.
    Invalid,
    /// A verified header of a format version this crate does not read.
    Version(u16),
    /// A verified header of this version with a nonzero reserved field.
    Reserved(u16),
}

impl Header {
    /// The 20 bytes the header CRC covers.
    fn body(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN);
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&self.base_index.to_le_bytes());
        out
    }

    /// The header CRC. The first frame of the log chains to it.
    pub fn crc(&self) -> u32 {
        crc32c::crc32c(&self.body())
    }

    /// The header as stored: [`HEADER_LEN`] bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = self.body();
        let crc = crc32c::crc32c(&out);
        out.extend_from_slice(&crc.to_le_bytes());
        out
    }

    /// Decodes a stored header. Magic and CRC are checked before the
    /// version, so a torn header reads as invalid, never as another version.
    ///
    /// # Errors
    ///
    /// [`HeaderError::Invalid`] when the magic or the CRC does not verify,
    /// [`HeaderError::Version`] for a verified header of another version,
    /// and [`HeaderError::Reserved`] when its reserved field is not zero.
    pub fn decode(bytes: [u8; HEADER_LEN]) -> Result<Self, HeaderError> {
        let [
            m0,
            m1,
            m2,
            m3,
            m4,
            m5,
            m6,
            m7,
            v0,
            v1,
            r0,
            r1,
            b0,
            b1,
            b2,
            b3,
            b4,
            b5,
            b6,
            b7,
            c0,
            c1,
            c2,
            c3,
        ] = bytes;
        let body = [
            m0, m1, m2, m3, m4, m5, m6, m7, v0, v1, r0, r1, b0, b1, b2, b3, b4, b5, b6, b7,
        ];
        let crc = u32::from_le_bytes([c0, c1, c2, c3]);
        if [m0, m1, m2, m3, m4, m5, m6, m7] != MAGIC || crc32c::crc32c(&body) != crc {
            return Err(HeaderError::Invalid);
        }
        match (u16::from_le_bytes([v0, v1]), u16::from_le_bytes([r0, r1])) {
            (VERSION, 0) => Ok(Self {
                base_index: u64::from_le_bytes([b0, b1, b2, b3, b4, b5, b6, b7]),
            }),
            (VERSION, reserved) => Err(HeaderError::Reserved(reserved)),
            (version, _) => Err(HeaderError::Version(version)),
        }
    }
}

/// The fixed-size head of a frame: the [`FRAME_HEAD_LEN`] bytes before its
/// payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameHead {
    /// What the frame carries.
    pub kind: Kind,
    /// Payload length in bytes.
    pub len: u32,
    /// Index of a data frame; for a marker, the next data index.
    pub index: u64,
    /// The chained CRC of the frame.
    pub crc: u32,
}

/// Why bytes do not decode as the expected next frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// The bytes end inside the frame.
    Truncated,
    /// The kind byte names no kind. Zero never does.
    Kind(u8),
    /// A marker whose length is not [`MARKER_LEN`].
    MarkerLen(u32),
    /// A data payload longer than the cap, found from the head alone before
    /// any payload is read.
    TooLong(u32),
    /// The frame carries another index than the expected one.
    Index {
        /// The index the frame should carry.
        expected: u64,
        /// The index it carries.
        found: u64,
    },
    /// The CRC does not verify behind the expected predecessor.
    Crc,
}

impl FrameHead {
    /// Decodes a frame head and checks its kind, and its length against the
    /// kind and `max_payload`. Index and CRC need the chain and the payload:
    /// see [`FrameHead::verify`].
    ///
    /// # Errors
    ///
    /// [`FrameError::Kind`], [`FrameError::MarkerLen`] or
    /// [`FrameError::TooLong`].
    pub fn decode(bytes: [u8; FRAME_HEAD_LEN], max_payload: u32) -> Result<Self, FrameError> {
        let [
            kind,
            l0,
            l1,
            l2,
            l3,
            i0,
            i1,
            i2,
            i3,
            i4,
            i5,
            i6,
            i7,
            c0,
            c1,
            c2,
            c3,
        ] = bytes;
        let kind = Kind::from_byte(kind).ok_or(FrameError::Kind(kind))?;
        let len = u32::from_le_bytes([l0, l1, l2, l3]);
        check_len(kind, len, max_payload)?;
        Ok(Self {
            kind,
            len,
            index: u64::from_le_bytes([i0, i1, i2, i3, i4, i5, i6, i7]),
            crc: u32::from_le_bytes([c0, c1, c2, c3]),
        })
    }

    /// Checks that this is the expected next frame: it carries `index`, and
    /// its CRC verifies over `payload` behind `prev_crc`. `payload` must be
    /// the `len` bytes that follow the head.
    ///
    /// # Errors
    ///
    /// [`FrameError::Index`] or [`FrameError::Crc`].
    pub fn verify(&self, prev_crc: u32, index: u64, payload: &[u8]) -> Result<(), FrameError> {
        if self.index != index {
            return Err(FrameError::Index {
                expected: index,
                found: self.index,
            });
        }
        if frame_crc(prev_crc, self.kind, self.len, self.index, payload) != self.crc {
            return Err(FrameError::Crc);
        }
        Ok(())
    }

    /// Size of the whole frame, head and payload, in bytes.
    pub fn frame_len(&self) -> u64 {
        u64::from(self.len).saturating_add(FRAME_HEAD_LEN as u64)
    }
}

/// A frame decoded from the front of a buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame<'a> {
    /// The verified head.
    pub head: FrameHead,
    /// The payload, borrowed from the buffer.
    pub payload: &'a [u8],
}

/// Appends one frame to `out`, chained to `prev_crc`, and returns its CRC,
/// which the next frame chains to.
///
/// # Errors
///
/// [`FrameError::MarkerLen`] for a marker payload that is not
/// [`MARKER_LEN`] bytes, [`FrameError::TooLong`] for a data payload above
/// `max_payload`. `out` is unchanged on error.
pub fn encode_frame(
    out: &mut Vec<u8>,
    prev_crc: u32,
    kind: Kind,
    index: u64,
    payload: &[u8],
    max_payload: u32,
) -> Result<u32, FrameError> {
    // A payload of 4 GiB or more has no u32 length: it is too long for any cap.
    let len = u32::try_from(payload.len()).or(Err(FrameError::TooLong(u32::MAX)))?;
    check_len(kind, len, max_payload)?;
    let crc = frame_crc(prev_crc, kind, len, index, payload);
    out.push(kind as u8);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&index.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(payload);
    Ok(crc)
}

/// Decodes the frame at the front of `buf` as the next frame after
/// `prev_crc`, expected at `index`. Kind and length are checked before the
/// payload is touched. Allocates nothing.
///
/// # Errors
///
/// [`FrameError::Truncated`] when `buf` ends inside the frame, and every
/// error of [`FrameHead::decode`] and [`FrameHead::verify`].
pub fn decode_frame(
    buf: &[u8],
    prev_crc: u32,
    index: u64,
    max_payload: u32,
) -> Result<Frame<'_>, FrameError> {
    let (head, rest) = buf
        .split_first_chunk::<FRAME_HEAD_LEN>()
        .ok_or(FrameError::Truncated)?;
    let head = FrameHead::decode(*head, max_payload)?;
    let payload = rest.get(..head.len as usize).ok_or(FrameError::Truncated)?;
    head.verify(prev_crc, index, payload)?;
    Ok(Frame { head, payload })
}

/// Checks a payload length against its kind and the cap.
fn check_len(kind: Kind, len: u32, max_payload: u32) -> Result<(), FrameError> {
    match kind {
        Kind::Marker if len != MARKER_LEN => Err(FrameError::MarkerLen(len)),
        Kind::Data if len > max_payload => Err(FrameError::TooLong(len)),
        _ => Ok(()),
    }
}

/// CRC32C of `prev_crc || kind || len || index || payload`.
fn frame_crc(prev_crc: u32, kind: Kind, len: u32, index: u64, payload: &[u8]) -> u32 {
    let mut crc = crc32c::crc32c(&prev_crc.to_le_bytes());
    crc = crc32c::crc32c_append(crc, &[kind as u8]);
    crc = crc32c::crc32c_append(crc, &len.to_le_bytes());
    crc = crc32c::crc32c_append(crc, &index.to_le_bytes());
    crc32c::crc32c_append(crc, payload)
}

impl fmt::Display for HeaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => f.write_str("invalid log header"),
            Self::Version(version) => write!(f, "unknown log format version {version}"),
            Self::Reserved(value) => write!(f, "reserved header field is {value}, not 0"),
        }
    }
}

impl std::error::Error for HeaderError {}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("frame ends early"),
            Self::Kind(kind) => write!(f, "unknown frame kind {kind}"),
            Self::MarkerLen(len) => write!(f, "open marker of {len} bytes"),
            Self::TooLong(len) => write!(f, "payload of {len} bytes exceeds the cap"),
            Self::Index { expected, found } => {
                write!(f, "frame index {found}, expected {expected}")
            }
            Self::Crc => f.write_str("frame CRC does not verify"),
        }
    }
}

impl std::error::Error for FrameError {}

#[cfg(test)]
mod tests;
