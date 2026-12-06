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

//! The state machine of handoff section 8.1, as amended for D1 C: a model
//! of the log and the checks of invariants I1 to I5 and I7 after every
//! step. The property test (`tests/properties.rs`) and the fuzz target
//! `ops` (`fuzz/fuzz_targets/ops.rs`, which includes this file by path)
//! both drive it, so both check one model.
//!
//! The model is `A`, the payloads appended since the last open, and `s`,
//! the records the last successful flush or open covered. Storage starts
//! empty, and the first open is an operation like any other, so the fuse
//! can blow inside it.

#![allow(clippy::arithmetic_side_effects)]

use another_block_in_the_wal::sim::{Crash, Fuse, SimStorage};
use another_block_in_the_wal::{Error, Log, Options};

/// Fails the step with a message that names the broken invariant.
macro_rules! ensure {
    ($holds:expr, $($message:tt)+) => {
        if !$holds {
            return Err(format!($($message)+));
        }
    };
}

/// One operation of the machine.
#[derive(Clone, Debug)]
pub enum Op {
    /// Opens the log unless one is running.
    Open,
    /// Appends a record.
    Append(Vec<u8>),
    /// One step of the flusher.
    Flush,
    /// Drops the log without a crash, so pending writes stay pending, and
    /// opens it again.
    Reopen,
    /// Crashes the disk; the process dies with it.
    Crash(Crash),
    /// Arms the fuse: the k-th storage call from now fails or crashes.
    ArmFuse(u32, Fuse),
}

/// The disk, the log under test, and the model.
pub struct Machine {
    /// Base index and cap of every open.
    options: Options,
    /// The simulated disk.
    sim: SimStorage,
    /// The running log, if any.
    log: Option<Log<SimStorage>>,
    /// `A`: the payloads appended since the last open.
    appended: Vec<Vec<u8>>,
    /// `s`: records the last successful flush or open covered.
    synced: usize,
    /// The fuse armed and not yet blown.
    fuse: Option<Fuse>,
    /// Whether an injected error has poisoned the running log.
    poisoned: bool,
}

/// The payloads of every record of `log`; a failed read names the
/// invariant whose check needed it.
fn payloads(log: &Log<SimStorage>, invariant: &str) -> Result<Vec<Vec<u8>>, String> {
    log.iter_from(0)
        .map(|record| {
            record
                .map(|record| record.payload)
                .map_err(|error| format!("{invariant}: read failed: {error}"))
        })
        .collect()
}

impl Machine {
    /// Empty storage, no log, an empty model.
    pub fn new(options: Options) -> Self {
        Self {
            options,
            sim: SimStorage::new(),
            log: None,
            appended: Vec::new(),
            synced: 0,
            fuse: None,
            poisoned: false,
        }
    }

    /// Runs one operation, then checks the invariants.
    ///
    /// # Errors
    ///
    /// A message naming the invariant the step broke.
    pub fn step(&mut self, op: &Op) -> Result<(), String> {
        match op {
            Op::Open if self.log.is_none() => self.open()?,
            Op::Open => {}
            Op::Append(payload) => self.append(payload)?,
            Op::Flush => self.flush()?,
            Op::Reopen => {
                self.log = None;
                self.open()?;
            }
            Op::Crash(crash) => {
                self.sim.crash(crash);
                self.log = None;
            }
            Op::ArmFuse(after, fuse) => {
                self.sim.arm_fuse(*after, fuse.clone());
                self.fuse = Some(fuse.clone());
            }
        }
        self.check()
    }

    /// Opens the log and checks I1 to I4 against the model.
    fn open(&mut self) -> Result<(), String> {
        self.poisoned = false;
        let log = match Log::open(self.sim.clone(), self.options) {
            Ok((log, _)) => log,
            Err(error) => {
                ensure!(
                    self.fuse.is_some() && self.sim.blown(),
                    "I1 to I3: open failed without an injected fault: {error}"
                );
                self.fuse = None;
                return Ok(());
            }
        };
        // I3 on a copy of the disk, so the armed fuse sees no extra call.
        let (twin, recovery) = Log::open(self.sim.fork(), self.options)
            .map_err(|error| format!("I3: opening again failed: {error}"))?;
        ensure!(
            recovery.cut == 0,
            "I3: opening again cut {} bytes",
            recovery.cut
        );
        ensure!(
            recovery.fault.is_none(),
            "I3: opening again found {:?}",
            recovery.fault
        );
        let records = payloads(&twin, "I3")?;
        ensure!(
            log.len() == records.len() as u64,
            "I3: opening again changed R from {} to {} records",
            log.len(),
            records.len()
        );
        ensure!(
            self.appended.starts_with(&records),
            "I1: R {:?} is not a prefix of A {:?}",
            records,
            self.appended
        );
        ensure!(
            records.len() >= self.synced,
            "I2: R holds {} records, the last flush covered {}",
            records.len(),
            self.synced
        );
        // I4: A starts again from R; the open ended with a flush.
        self.synced = records.len();
        self.appended = records;
        self.log = Some(log);
        Ok(())
    }

    /// Appends a record and checks I4 and I7.
    fn append(&mut self, payload: &[u8]) -> Result<(), String> {
        let Some(log) = self.log.as_mut() else {
            return Ok(());
        };
        let appended = log.append(payload);
        if self.poisoned {
            ensure!(
                matches!(appended, Err(Error::Poisoned)),
                "I7: append on a poisoned log returned {appended:?}"
            );
            return Ok(());
        }
        match appended {
            Ok(index) => {
                let expected = self.options.base_index + self.appended.len() as u64;
                ensure!(
                    index == expected,
                    "I4: append returned index {index}, len(R) gives {expected}"
                );
                self.appended.push(payload.to_vec());
                Ok(())
            }
            Err(error) => self.fault(&error, Some(payload), "I4: append"),
        }
    }

    /// One flusher step; a successful one moves `s`.
    fn flush(&mut self) -> Result<(), String> {
        let Some(log) = self.log.as_mut() else {
            return Ok(());
        };
        let flushed = log.flush();
        if self.poisoned {
            ensure!(
                matches!(flushed, Err(Error::Poisoned)),
                "I7: flush on a poisoned log returned {flushed:?}"
            );
            return Ok(());
        }
        match flushed {
            Ok(()) => {
                self.synced = self.appended.len();
                Ok(())
            }
            Err(error) => self.fault(&error, None, "I2: flush"),
        }
    }

    /// A call failed: only the armed fuse may cause that. A crash fuse took
    /// the process down with the disk, after an append that may persist; an
    /// error fuse poisoned the log. `call` names the call and the invariant
    /// a spurious failure breaks.
    fn fault(&mut self, error: &Error, payload: Option<&[u8]>, call: &str) -> Result<(), String> {
        ensure!(
            self.fuse.is_some() && self.sim.blown() && matches!(error, Error::Io(_)),
            "{call} failed without an injected fault: {error}"
        );
        if let Some(Fuse::Crash(_)) = self.fuse.take() {
            self.appended.extend(payload.map(<[u8]>::to_vec));
            self.log = None;
        } else {
            self.poisoned = true;
        }
        Ok(())
    }

    /// Checks I5 and I7 on the running log, and that `durable_len` is `s`,
    /// poisoned or not: a failed call never moves the watermark.
    fn check(&mut self) -> Result<(), String> {
        let Some(log) = self.log.as_mut() else {
            return Ok(());
        };
        ensure!(
            log.durable_len() == self.synced as u64,
            "I2: durable_len {} is not s {}",
            log.durable_len(),
            self.synced
        );
        if self.poisoned {
            let read = log.read(self.options.base_index);
            ensure!(
                matches!(read, Err(Error::Poisoned)),
                "I7: read returned {read:?}"
            );
            let item = log
                .iter_from(self.options.base_index)
                .find(|item| !matches!(item, Err(Error::Poisoned)));
            ensure!(item.is_none(), "I7: iter_from yielded {item:?}");
            let append = log.append(b"probe");
            ensure!(
                matches!(append, Err(Error::Poisoned)),
                "I7: append returned {append:?}"
            );
            let flush = log.flush();
            ensure!(
                matches!(flush, Err(Error::Poisoned)),
                "I7: flush returned {flush:?}"
            );
            return Ok(());
        }
        ensure!(
            log.len() == self.appended.len() as u64,
            "I5: len {} is not len(A) {}",
            log.len(),
            self.appended.len()
        );
        if self.fuse.is_none() {
            let records = payloads(log, "I5")?;
            ensure!(
                records == self.appended,
                "I5: iteration returned {records:?}, A is {:?}",
                self.appended
            );
        }
        Ok(())
    }
}
