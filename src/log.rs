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

//! The replay log: open with recovery, append, flush, read.

use crate::codec::{
    self, FRAME_HEAD_LEN, FRAMES_START, FrameError, FrameHead, HEADER_LEN, Header, HeaderError,
    Kind, SLOT_LEN, SLOT_OFFSETS, Slot,
};
use crate::{Error, OpenError, Options, Storage};
use std::cell::Cell;
use std::io;

/// One record of the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// Its index.
    pub index: u64,
    /// Its payload.
    pub payload: Vec<u8>,
}

/// What [`Log::open`] found, and what it cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Recovery {
    /// Frames that verified and were kept: records and open markers.
    pub frames: u64,
    /// Bytes cut off after the last kept frame.
    pub cut: u64,
    /// Why the scan stopped before the end of the storage, if it did.
    pub fault: Option<FrameError>,
}

/// Where the frame of a record lies, and the CRC it chains to.
#[derive(Clone, Copy, Debug)]
struct Entry {
    /// Offset of the frame.
    offset: u64,
    /// CRC of the frame before it.
    prev_crc: u32,
}

/// What the scan of the frames found.
struct Scan {
    /// Every record that verified.
    entries: Vec<Entry>,
    /// End of the last frame that verified.
    end: u64,
    /// CRC of that frame.
    last_crc: u32,
    /// Epoch of the last open marker; 0 before the first.
    epoch: u64,
    /// Frames that verified.
    frames: u64,
    /// Why the scan stopped before the end, if it did.
    fault: Option<FrameError>,
}

/// An append-only, checksummed replay log on a [`Storage`].
///
/// [`Log::append`] writes a record and leaves it pending; [`Log::flush`]
/// makes every pending record durable and advances [`Log::durable_len`].
/// Any I/O error poisons the log: `append`, `flush` and `read` fail with
/// [`Error::Poisoned`], and `iter_from` yields only that error, until the
/// storage is opened again.
#[derive(Debug)]
pub struct Log<S: Storage> {
    /// The bytes.
    storage: S,
    /// The cap a payload must fit.
    max_payload: u32,
    /// Index of the first record.
    base_index: u64,
    /// The offset table: every record, in order.
    entries: Vec<Entry>,
    /// End of the last frame.
    end: u64,
    /// CRC of the last frame, which the next one chains to.
    last_crc: u32,
    /// The newest frontier slot, written or found.
    slot: Slot,
    /// Records the last successful flush made durable.
    durable: u64,
    /// Whether an I/O error has poisoned the log.
    poisoned: Cell<bool>,
}

impl<S: Storage> Log<S> {
    /// Opens the log on `storage`. Storage without a valid header that is no
    /// longer than one holds a torn creation, and gets a new log whose first
    /// record has index `options.base_index`.
    ///
    /// Recovery scans every frame. A fault below the durable frontier fails;
    /// a fault at or above it is cut, with everything after it. Then an open
    /// marker with the next epoch is appended and flushed, so the cut is
    /// durable and this run starts a chain no earlier run produced.
    ///
    /// # Errors
    ///
    /// [`OpenError::Io`] for an I/O error; [`OpenError::Header`] for a header
    /// that does not verify on longer storage, or names another version;
    /// [`OpenError::Frontier`] and [`OpenError::Corrupt`] when bytes that a
    /// sync covered have changed.
    pub fn open(mut storage: S, options: Options) -> Result<(Self, Recovery), OpenError> {
        let len = storage.len().map_err(OpenError::Io)?;
        let (header, len) = match read_header(&storage, len)? {
            Some(header) => {
                // A header that a creation with a failed sync left behind
                // reads as valid without being durable. It must be durable
                // before anything is written after it.
                storage.sync().map_err(OpenError::Io)?;
                (header, len)
            }
            None => (create(&mut storage, options.base_index)?, HEADER_LEN as u64),
        };
        let slot = read_frontier(&storage, len)?;
        let scan = scan(&storage, &header, len, slot.frontier, options.max_payload)?;
        if scan.fault.is_some() {
            storage.truncate(scan.end).map_err(OpenError::Io)?;
        }
        let recovery = Recovery {
            frames: scan.frames,
            cut: len.saturating_sub(scan.end),
            fault: scan.fault,
        };
        let mut log = Self {
            storage,
            max_payload: options.max_payload,
            base_index: header.base_index,
            entries: scan.entries,
            end: scan.end,
            last_crc: scan.last_crc,
            slot,
            durable: 0,
            poisoned: Cell::new(false),
        };
        let epoch = scan.epoch.saturating_add(1).to_le_bytes();
        log.write_frame(Kind::Marker, &epoch)
            .map_err(OpenError::Io)?;
        log.persist().map_err(OpenError::Io)?;
        Ok((log, recovery))
    }

    /// Appends a record and returns its index. The record stays pending
    /// until a later [`Log::flush`] returns.
    ///
    /// # Errors
    ///
    /// [`Error::TooLarge`] for a payload above the cap, [`Error::Full`] when
    /// no index is left, [`Error::Poisoned`], and [`Error::Io`], which
    /// poisons the log.
    pub fn append(&mut self, payload: &[u8]) -> Result<u64, Error> {
        self.check()?;
        if payload.len() > self.max_payload as usize {
            return Err(Error::TooLarge {
                len: payload.len(),
                max: self.max_payload,
            });
        }
        let index = self.next_index();
        // The index after this one must exist, for the marker of the next open.
        index.checked_add(1).ok_or(Error::Full)?;
        self.write_frame(Kind::Data, payload)
            .map_err(|error| self.poison(error))?;
        Ok(index)
    }

    /// Makes every pending record durable: syncs the storage, writes the
    /// older frontier slot, and syncs again. Then [`Log::durable_len`]
    /// equals [`Log::len`]. With nothing pending it does no I/O.
    ///
    /// # Errors
    ///
    /// [`Error::Poisoned`], and [`Error::Io`], which poisons the log and
    /// leaves [`Log::durable_len`] where it was.
    pub fn flush(&mut self) -> Result<(), Error> {
        self.check()?;
        self.persist().map_err(|error| self.poison(error))
    }

    /// The payload of the record at `index`, or `None` outside the log.
    ///
    /// # Errors
    ///
    /// [`Error::Poisoned`], [`Error::Corrupt`] when the stored frame no
    /// longer verifies, and [`Error::Io`], which poisons the log.
    pub fn read(&self, index: u64) -> Result<Option<Vec<u8>>, Error> {
        self.check()?;
        let position = index
            .checked_sub(self.base_index)
            .and_then(|position| usize::try_from(position).ok());
        match position.and_then(|position| self.entries.get(position)) {
            Some(entry) => self.read_entry(*entry, index).map(Some),
            None => Ok(None),
        }
    }

    /// Every record from `index` on, in order. Each item can fail as
    /// [`Log::read`] does.
    pub fn iter_from(&self, index: u64) -> impl Iterator<Item = Result<Record, Error>> + '_ {
        let skip = usize::try_from(index.saturating_sub(self.base_index)).unwrap_or(usize::MAX);
        self.entries
            .iter()
            .enumerate()
            .skip(skip)
            .map(|(position, entry)| {
                let index = self.base_index.saturating_add(position as u64);
                self.check()?;
                let payload = self.read_entry(*entry, index)?;
                Ok(Record { index, payload })
            })
    }

    /// Number of records.
    pub fn len(&self) -> u64 {
        self.entries.len() as u64
    }

    /// Whether the log holds no record.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Number of records that the last successful flush made durable: the
    /// durable watermark.
    pub fn durable_len(&self) -> u64 {
        self.durable
    }

    /// Index of the first record.
    pub fn base_index(&self) -> u64 {
        self.base_index
    }

    /// Index the next record gets.
    fn next_index(&self) -> u64 {
        self.base_index.saturating_add(self.len())
    }

    /// Fails once an I/O error has poisoned the log.
    fn check(&self) -> Result<(), Error> {
        if self.poisoned.get() {
            return Err(Error::Poisoned);
        }
        Ok(())
    }

    /// Poisons the log with `error`.
    fn poison(&self, error: io::Error) -> Error {
        self.poisoned.set(true);
        Error::Io(error)
    }

    /// Writes one frame after the last, chained to it.
    fn write_frame(&mut self, kind: Kind, payload: &[u8]) -> io::Result<()> {
        let mut bytes = Vec::new();
        let index = self.next_index();
        let crc = codec::encode_frame(
            &mut bytes,
            self.last_crc,
            kind,
            index,
            payload,
            self.max_payload,
        )
        .map_err(io::Error::other)?;
        self.storage.write_at(self.end, &bytes)?;
        if kind == Kind::Data {
            let entry = Entry {
                offset: self.end,
                prev_crc: self.last_crc,
            };
            self.entries.push(entry);
        }
        self.end = self.end.saturating_add(bytes.len() as u64);
        self.last_crc = crc;
        Ok(())
    }

    /// Syncs, writes the older frontier slot, syncs again, and advances the
    /// durable watermark.
    fn persist(&mut self) -> io::Result<()> {
        if self.slot.frontier == self.end {
            return Ok(());
        }
        self.storage.sync()?;
        let slot = Slot {
            frontier: self.end,
            seq: self.slot.seq.wrapping_add(1),
        };
        let [even, odd] = SLOT_OFFSETS;
        let offset = if slot.seq & 1 == 0 { even } else { odd };
        self.storage.write_at(offset, &slot.encode())?;
        self.storage.sync()?;
        self.slot = slot;
        self.durable = self.len();
        Ok(())
    }

    /// Reads and verifies the frame of a record.
    fn read_entry(&self, entry: Entry, index: u64) -> Result<Vec<u8>, Error> {
        let frame = read_frame(
            &self.storage,
            entry.offset,
            self.end,
            entry.prev_crc,
            index,
            self.max_payload,
        )
        .map_err(|error| self.poison(error))?;
        frame
            .map(|(_, payload)| payload)
            .map_err(|fault| Error::Corrupt {
                offset: entry.offset,
                fault,
            })
    }
}

/// Reads the header. `None` means a torn creation: no valid header, on
/// storage no longer than one.
fn read_header<S: Storage>(storage: &S, len: u64) -> Result<Option<Header>, OpenError> {
    let mut bytes = [0; HEADER_LEN];
    if len >= HEADER_LEN as u64 {
        storage.read_at(0, &mut bytes).map_err(OpenError::Io)?;
    }
    match Header::decode(bytes) {
        Ok(header) => Ok(Some(header)),
        Err(HeaderError::Invalid) if len <= HEADER_LEN as u64 => Ok(None),
        Err(error) => Err(OpenError::Header(error)),
    }
}

/// Writes the header of a new log and syncs it alone. Until that sync
/// returns, a crash can only leave storage no longer than a header, which
/// the next open creates again.
fn create<S: Storage>(storage: &mut S, base_index: u64) -> Result<Header, OpenError> {
    let header = Header { base_index };
    storage
        .write_at(0, &header.encode())
        .map_err(OpenError::Io)?;
    storage.sync().map_err(OpenError::Io)?;
    Ok(header)
}

/// The newest valid frontier slot. Without one, nothing past the slots is
/// known to be durable.
fn read_frontier<S: Storage>(storage: &S, len: u64) -> Result<Slot, OpenError> {
    let mut slots = Vec::with_capacity(SLOT_OFFSETS.len());
    for offset in SLOT_OFFSETS {
        let mut bytes = [0; SLOT_LEN];
        if offset.saturating_add(SLOT_LEN as u64) <= len {
            storage.read_at(offset, &mut bytes).map_err(OpenError::Io)?;
        }
        slots.extend(Slot::decode(bytes));
    }
    let newest = slots
        .into_iter()
        .reduce(|a, b| if b.newer_than(&a) { b } else { a });
    match newest {
        None => Ok(Slot {
            frontier: FRAMES_START,
            seq: 0,
        }),
        Some(slot) if (FRAMES_START..=len).contains(&slot.frontier) => Ok(slot),
        Some(slot) => Err(OpenError::Frontier {
            frontier: slot.frontier,
            len,
        }),
    }
}

/// Scans the frames from the first one. A fault below `frontier` is an
/// error; at or above it the scan stops there.
fn scan<S: Storage>(
    storage: &S,
    header: &Header,
    len: u64,
    frontier: u64,
    max_payload: u32,
) -> Result<Scan, OpenError> {
    let mut scan = Scan {
        entries: Vec::new(),
        end: FRAMES_START,
        last_crc: header.crc(),
        epoch: 0,
        frames: 0,
        fault: None,
    };
    let mut index = header.base_index;
    while scan.end < len {
        let frame = read_frame(storage, scan.end, len, scan.last_crc, index, max_payload)
            .map_err(OpenError::Io)?;
        let (head, payload) = match frame {
            Ok(frame) => frame,
            Err(fault) if scan.end < frontier => {
                return Err(OpenError::Corrupt {
                    offset: scan.end,
                    fault,
                });
            }
            Err(fault) => {
                scan.fault = Some(fault);
                break;
            }
        };
        match head.kind {
            Kind::Data => {
                scan.entries.push(Entry {
                    offset: scan.end,
                    prev_crc: scan.last_crc,
                });
                index = index.saturating_add(1);
            }
            Kind::Marker => {
                scan.epoch = <[u8; 8]>::try_from(payload.as_slice()).map_or(0, u64::from_le_bytes);
            }
        }
        scan.last_crc = head.crc;
        scan.end = scan.end.saturating_add(head.frame_len());
        scan.frames = scan.frames.saturating_add(1);
    }
    Ok(scan)
}

/// Reads the frame at `offset` as the next one after `prev_crc`, expected
/// at `index`, on storage of `len` bytes. The payload is read only after
/// its length passed the cap. The outer error is an I/O error; the inner
/// one a frame that does not verify.
fn read_frame<S: Storage>(
    storage: &S,
    offset: u64,
    len: u64,
    prev_crc: u32,
    index: u64,
    max_payload: u32,
) -> io::Result<Result<(FrameHead, Vec<u8>), FrameError>> {
    let head_end = offset.saturating_add(FRAME_HEAD_LEN as u64);
    if head_end > len {
        return Ok(Err(FrameError::Truncated));
    }
    let mut bytes = [0; FRAME_HEAD_LEN];
    storage.read_at(offset, &mut bytes)?;
    let head = match FrameHead::decode(bytes, max_payload) {
        Ok(head) => head,
        Err(fault) => return Ok(Err(fault)),
    };
    if offset.saturating_add(head.frame_len()) > len {
        return Ok(Err(FrameError::Truncated));
    }
    let mut payload = vec![0; head.len as usize];
    storage.read_at(head_end, &mut payload)?;
    Ok(head
        .verify(prev_crc, index, &payload)
        .map(|()| (head, payload)))
}

#[cfg(test)]
#[cfg(feature = "sim")]
mod tests;
