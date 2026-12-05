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

//! A crash simulator for [`Storage`], behind the feature `sim`.
//!
//! [`SimStorage`] keeps a durable image, the operations issued since the last
//! sync, and a ghost image of the bytes truncations cut off. Reads see every
//! issued operation. A crash replaces the disk by what the crash model lets
//! survive: synced bytes unchanged, and each pending operation resolved on
//! its own by an [`Outcome`], so writes can persist out of order. A fuse makes
//! the k-th operation from now fail, with an I/O error or with a crash.
//!
//! Clones share one disk, so a test can crash the disk under a log that holds
//! a clone. The simulator is single-threaded and no method calls another
//! while it holds the disk, so its `RefCell` borrows never conflict.

use crate::Storage;
use std::cell::RefCell;
use std::io;
use std::rc::Rc;

/// Largest disk the simulator holds, 1 GiB, so a wild offset fails instead
/// of exhausting memory.
const MAX_DISK: usize = 1 << 30;

/// How a crash resolves one pending operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The operation never reached the disk.
    Drop,
    /// The operation reached the disk in full.
    Apply,
    /// A write reached the disk up to `n` modulo its length bytes, a prefix.
    /// A truncation is applied.
    Tear(u32),
    /// A write's range holds pseudo-random bytes drawn from this seed. A
    /// truncation is applied.
    Random(u64),
    /// A write's range holds the bytes it held before the write. A
    /// truncation is applied.
    Stale,
}

/// What fills the gap between the old end of the disk and a write that
/// persisted past it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gap {
    /// Pseudo-random bytes drawn from this seed and the gap's offset.
    Random(u64),
    /// The bytes the range held earlier: cut off by a truncation, or zeros.
    Stale,
}

/// One crash: an outcome for each pending operation, oldest first, and the
/// fill of every gap. Operations past the end of the list are dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Crash {
    /// Outcomes of the pending operations, oldest first.
    pub outcomes: Vec<Outcome>,
    /// Fill of every gap the crash leaves.
    pub gap: Gap,
}

/// What a blown fuse does to the operation it stops.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fuse {
    /// The operation fails with an I/O error and has no effect.
    Error,
    /// The disk crashes during the operation: a write or truncation joins
    /// the pending operations, then the crash resolves them all, and the
    /// operation fails.
    Crash(Crash),
}

/// An operation issued since the last sync.
#[derive(Clone, Debug)]
enum Op {
    /// `data` written at `offset`; `before` is what the range held then.
    Write {
        /// Start of the write.
        offset: usize,
        /// The bytes written.
        data: Vec<u8>,
        /// The bytes the range held before the write.
        before: Vec<u8>,
    },
    /// A cut or an extension to `len` bytes.
    Truncate {
        /// The new length.
        len: usize,
    },
}

/// The simulated disk behind every clone of a [`SimStorage`].
#[derive(Debug, Default)]
struct Disk {
    /// Bytes as of the last successful sync or crash.
    durable: Vec<u8>,
    /// Bytes as reads see them: `durable` with `pending` applied in order.
    current: Vec<u8>,
    /// Operations issued since the last sync, oldest first.
    pending: Vec<Op>,
    /// Bytes truncations cut off, at their offsets; zero where none were.
    ghost: Vec<u8>,
    /// The armed fuse: operations still allowed, and what stops the next.
    fuse: Option<(u32, Fuse)>,
    /// Whether the fuse armed last has blown.
    blown: bool,
}

/// A simulated disk under the crash model of the handoff.
#[derive(Clone, Debug, Default)]
pub struct SimStorage {
    /// The disk all clones share.
    disk: Rc<RefCell<Disk>>,
}

impl SimStorage {
    /// An empty disk.
    pub fn new() -> Self {
        Self::default()
    }

    /// Crashes the disk: every pending operation is resolved by its outcome
    /// in `crash`, and what survives becomes the disk.
    pub fn crash(&self, crash: &Crash) {
        self.disk.borrow_mut().crash(crash);
    }

    /// Arms the fuse: `after` more operations succeed, then `fuse` stops the
    /// next one. Replaces a fuse armed earlier.
    pub fn arm_fuse(&self, after: u32, fuse: Fuse) {
        let mut disk = self.disk.borrow_mut();
        disk.fuse = Some((after, fuse));
        disk.blown = false;
    }

    /// Whether the fuse armed last has blown.
    pub fn blown(&self) -> bool {
        self.disk.borrow().blown
    }

    /// The bytes reads see now.
    pub fn image(&self) -> Vec<u8> {
        self.disk.borrow().current.clone()
    }

    /// The bytes as of the last successful sync or crash.
    pub fn durable(&self) -> Vec<u8> {
        self.disk.borrow().durable.clone()
    }

    /// Number of operations issued since the last sync.
    pub fn pending(&self) -> usize {
        self.disk.borrow().pending.len()
    }

    /// An independent copy of the disk as it is now, without the fuse, so a
    /// test can open it without disturbing the original.
    pub fn fork(&self) -> Self {
        let disk = self.disk.borrow();
        let copy = Disk {
            durable: disk.durable.clone(),
            current: disk.current.clone(),
            pending: disk.pending.clone(),
            ghost: disk.ghost.clone(),
            fuse: None,
            blown: false,
        };
        Self {
            disk: Rc::new(RefCell::new(copy)),
        }
    }
}

impl Storage for SimStorage {
    fn len(&self) -> io::Result<u64> {
        let mut disk = self.disk.borrow_mut();
        disk.step(None)?;
        Ok(disk.current.len() as u64)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut disk = self.disk.borrow_mut();
        disk.step(None)?;
        let (start, end) = span(offset, buf.len())?;
        let bytes = disk
            .current
            .get(start..end)
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        buf.copy_from_slice(bytes);
        Ok(())
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        let (start, end) = span(offset, data.len())?;
        let mut disk = self.disk.borrow_mut();
        let before = disk.before(start, end);
        disk.step(Some(Op::Write {
            offset: start,
            data: data.to_vec(),
            before,
        }))
    }

    fn truncate(&mut self, len: u64) -> io::Result<()> {
        let (len, _) = span(len, 0)?;
        self.disk.borrow_mut().step(Some(Op::Truncate { len }))
    }

    fn sync(&mut self) -> io::Result<()> {
        let mut disk = self.disk.borrow_mut();
        disk.step(None)?;
        let disk = &mut *disk;
        disk.durable.clone_from(&disk.current);
        disk.pending.clear();
        Ok(())
    }
}

impl Disk {
    /// Runs one operation past the fuse. `op` is issued unless an error fuse
    /// stops it; a crash fuse issues it and then crashes the disk.
    fn step(&mut self, op: Option<Op>) -> io::Result<()> {
        let fuse = match self.fuse.take() {
            Some((0, fuse)) => Some(fuse),
            Some((after, fuse)) => {
                self.fuse = Some((after.saturating_sub(1), fuse));
                None
            }
            None => None,
        };
        self.blown |= fuse.is_some();
        if fuse != Some(Fuse::Error) {
            op.into_iter().for_each(|op| self.issue(op));
        }
        match fuse {
            None => Ok(()),
            Some(Fuse::Error) => Err(io::Error::other("injected I/O error")),
            Some(Fuse::Crash(crash)) => {
                self.crash(&crash);
                Err(io::Error::other("simulated crash"))
            }
        }
    }

    /// Applies `op` to what reads see and keeps it pending. A truncation
    /// moves the bytes it cuts off into the ghost image.
    fn issue(&mut self, op: Op) {
        match &op {
            Op::Write { offset, data, .. } => put(&mut self.current, *offset, data),
            Op::Truncate { len } => {
                if let Some(cut) = self.current.get(*len..) {
                    put(&mut self.ghost, *len, cut);
                }
                self.current.resize(*len, 0);
            }
        }
        self.pending.push(op);
    }

    /// What the range `start..end` holds now: the current bytes, else the
    /// bytes a truncation cut off there, else zeros.
    fn before(&self, start: usize, end: usize) -> Vec<u8> {
        (start..end)
            .map(|at| self.current.get(at).or(self.ghost.get(at)).copied())
            .map(|byte| byte.unwrap_or(0))
            .collect()
    }

    /// Resolves every pending operation on the durable image by its outcome
    /// in `crash`; the result becomes the whole disk.
    fn crash(&mut self, crash: &Crash) {
        let mut image = std::mem::take(&mut self.durable);
        for (at, op) in std::mem::take(&mut self.pending).into_iter().enumerate() {
            let outcome = crash.outcomes.get(at).copied().unwrap_or(Outcome::Drop);
            match (op, outcome) {
                (_, Outcome::Drop) => {}
                (Op::Truncate { len }, _) => image.resize(len, 0),
                (
                    Op::Write {
                        offset,
                        data,
                        before,
                    },
                    outcome,
                ) => {
                    let bytes = match outcome {
                        Outcome::Tear(n) => torn(data, n),
                        Outcome::Random(seed) => random(seed, data.len()),
                        Outcome::Stale => before,
                        _ => data,
                    };
                    if !bytes.is_empty() && image.len() < offset {
                        let fill = gap(crash.gap, &self.ghost, image.len(), offset);
                        image.extend(fill);
                    }
                    put(&mut image, offset, &bytes);
                }
            }
        }
        self.current.clone_from(&image);
        self.durable = image;
    }
}

/// Checks that `len` bytes at `offset` fit the simulated disk and returns
/// the range as indices.
fn span(offset: u64, len: usize) -> io::Result<(usize, usize)> {
    let start = usize::try_from(offset).unwrap_or(usize::MAX);
    let end = start.saturating_add(len);
    if end > MAX_DISK {
        return Err(io::Error::other("beyond the simulated disk"));
    }
    Ok((start, end))
}

/// Writes `data` into `image` at `offset`, growing it with zeros first when
/// it ends before `offset`.
fn put(image: &mut Vec<u8>, offset: usize, data: &[u8]) {
    if image.len() < offset {
        image.resize(offset, 0);
    }
    let end = offset.saturating_add(data.len()).min(image.len());
    image.splice(offset..end, data.iter().copied());
}

/// The prefix of a write that a tear at `n` leaves: `n` modulo its length
/// bytes.
fn torn(data: Vec<u8>, n: u32) -> Vec<u8> {
    let keep = (n as usize).checked_rem(data.len()).unwrap_or(0);
    data.into_iter().take(keep).collect()
}

/// The fill of the gap `start..end`.
fn gap(gap: Gap, ghost: &[u8], start: usize, end: usize) -> Vec<u8> {
    match gap {
        Gap::Random(seed) => random(seed ^ start as u64, end.saturating_sub(start)),
        Gap::Stale => (start..end)
            .map(|at| ghost.get(at).copied().unwrap_or(0))
            .collect(),
    }
}

/// `len` pseudo-random bytes from `seed` (splitmix64), so a seed in a
/// counterexample replays the same bytes.
fn random(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed;
    std::iter::repeat_with(|| {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)).to_le_bytes()
    })
    .flatten()
    .take(len)
    .collect()
}

#[cfg(test)]
mod tests;
