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

//! The state machine of handoff section 8.1, as amended for D1 C: random
//! sequences of opens, appends, flushes, reopens, crashes and armed fuses
//! run against a model of the log, and invariants I1 to I5 and I7 are
//! checked after every step.
//!
//! The model is `A`, the payloads appended since the last open, and `s`,
//! the records the last successful flush or open covered. Storage starts
//! empty, and the first open is an operation like any other, so the fuse
//! can blow inside it.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use another_block_in_the_wal::sim::{Crash, Fuse, Gap, Outcome, SimStorage};
use another_block_in_the_wal::{Error, Log, Options};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::{FileFailurePersistence, TestCaseError};

/// Base index 7, so indices and positions differ, and a cap of 64 bytes.
const OPTIONS: Options = Options {
    base_index: 7,
    max_payload: 64,
};

/// One operation of the machine.
#[derive(Clone, Debug)]
enum Op {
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
struct Machine {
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

/// A failure with a message that names the broken invariant.
fn fail(message: String) -> TestCaseError {
    TestCaseError::fail(message)
}

/// The payloads of every record of `log`.
fn payloads(log: &Log<SimStorage>) -> Result<Vec<Vec<u8>>, TestCaseError> {
    log.iter_from(0)
        .map(|record| {
            record
                .map(|record| record.payload)
                .map_err(|error| fail(format!("read failed: {error}")))
        })
        .collect()
}

impl Machine {
    /// Empty storage, no log, an empty model.
    fn new() -> Self {
        Self {
            sim: SimStorage::new(),
            log: None,
            appended: Vec::new(),
            synced: 0,
            fuse: None,
            poisoned: false,
        }
    }

    /// Runs one operation, then checks the invariants.
    fn step(&mut self, op: &Op) -> Result<(), TestCaseError> {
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
    fn open(&mut self) -> Result<(), TestCaseError> {
        self.poisoned = false;
        let log = match Log::open(self.sim.clone(), OPTIONS) {
            Ok((log, _)) => log,
            Err(error) => {
                prop_assert!(
                    self.fuse.is_some() && self.sim.blown(),
                    "open failed without an injected fault: {error}"
                );
                self.fuse = None;
                return Ok(());
            }
        };
        // I3 on a copy of the disk, so the armed fuse sees no extra call.
        let (twin, recovery) = Log::open(self.sim.fork(), OPTIONS)
            .map_err(|error| fail(format!("I3: opening again failed: {error}")))?;
        prop_assert_eq!(recovery.cut, 0, "I3: opening again cut bytes");
        prop_assert_eq!(recovery.fault, None, "I3: opening again found a fault");
        let records = payloads(&twin)?;
        prop_assert_eq!(
            log.len(),
            records.len() as u64,
            "I3: opening again changed R"
        );
        prop_assert!(
            self.appended.starts_with(&records),
            "I1: R {:?} is not a prefix of A {:?}",
            records,
            self.appended
        );
        prop_assert!(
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
    fn append(&mut self, payload: &[u8]) -> Result<(), TestCaseError> {
        let Some(log) = self.log.as_mut() else {
            return Ok(());
        };
        let appended = log.append(payload);
        if self.poisoned {
            prop_assert!(
                matches!(appended, Err(Error::Poisoned)),
                "I7: append on a poisoned log returned {:?}",
                appended
            );
            return Ok(());
        }
        match appended {
            Ok(index) => {
                let expected = OPTIONS.base_index + self.appended.len() as u64;
                prop_assert_eq!(index, expected, "I4: appends continue at len(R)");
                self.appended.push(payload.to_vec());
                Ok(())
            }
            Err(error) => self.fault(&error, Some(payload)),
        }
    }

    /// One flusher step; a successful one moves `s`.
    fn flush(&mut self) -> Result<(), TestCaseError> {
        let Some(log) = self.log.as_mut() else {
            return Ok(());
        };
        let flushed = log.flush();
        if self.poisoned {
            prop_assert!(
                matches!(flushed, Err(Error::Poisoned)),
                "I7: flush on a poisoned log returned {:?}",
                flushed
            );
            return Ok(());
        }
        match flushed {
            Ok(()) => {
                self.synced = self.appended.len();
                Ok(())
            }
            Err(error) => self.fault(&error, None),
        }
    }

    /// A call failed: only the armed fuse may cause that. A crash fuse took
    /// the process down with the disk, after an append that may persist; an
    /// error fuse poisoned the log.
    fn fault(&mut self, error: &Error, payload: Option<&[u8]>) -> Result<(), TestCaseError> {
        prop_assert!(
            self.fuse.is_some() && self.sim.blown() && matches!(error, Error::Io(_)),
            "a call failed without an injected fault: {error}"
        );
        if let Some(Fuse::Crash(_)) = self.fuse.take() {
            self.appended.extend(payload.map(<[u8]>::to_vec));
            self.log = None;
        } else {
            self.poisoned = true;
        }
        Ok(())
    }

    /// Checks I5 and I7 on the running log, and that `durable_len` is `s`.
    fn check(&mut self) -> Result<(), TestCaseError> {
        let Some(log) = self.log.as_mut() else {
            return Ok(());
        };
        if self.poisoned {
            prop_assert!(
                matches!(log.read(OPTIONS.base_index), Err(Error::Poisoned)),
                "I7: read"
            );
            prop_assert!(
                matches!(log.append(b"probe"), Err(Error::Poisoned)),
                "I7: append"
            );
            prop_assert!(matches!(log.flush(), Err(Error::Poisoned)), "I7: flush");
            return Ok(());
        }
        prop_assert_eq!(
            log.durable_len(),
            self.synced as u64,
            "durable_len is not s"
        );
        prop_assert_eq!(log.len(), self.appended.len() as u64, "len is not len(A)");
        if self.fuse.is_none() {
            let records = payloads(log)?;
            prop_assert_eq!(&records, &self.appended, "I5: iteration differs from A");
        }
        Ok(())
    }
}

/// Mostly 0 to 8 bytes over two symbols, so equal-length and identical
/// rewrites are common; sometimes up to 64 arbitrary bytes.
fn payload() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        9 => vec(prop_oneof![Just(b'a'), Just(b'b')], 0..=8),
        1 => vec(any::<u8>(), 0..=64),
    ]
}

/// One adversary outcome of the crash model.
fn outcome() -> impl Strategy<Value = Outcome> {
    prop_oneof![
        Just(Outcome::Drop),
        Just(Outcome::Apply),
        any::<u32>().prop_map(Outcome::Tear),
        any::<u64>().prop_map(Outcome::Random),
        Just(Outcome::Stale),
    ]
}

/// A crash: outcomes for up to eight pending operations, and a gap fill.
fn crash() -> impl Strategy<Value = Crash> {
    let gap = prop_oneof![any::<u64>().prop_map(Gap::Random), Just(Gap::Stale)];
    (vec(outcome(), 0..8), gap).prop_map(|(outcomes, gap)| Crash { outcomes, gap })
}

/// One operation of the machine.
fn op() -> impl Strategy<Value = Op> {
    let fuse = prop_oneof![Just(Fuse::Error), crash().prop_map(Fuse::Crash)];
    prop_oneof![
        2 => Just(Op::Open),
        8 => payload().prop_map(Op::Append),
        3 => Just(Op::Flush),
        1 => Just(Op::Reopen),
        2 => crash().prop_map(Op::Crash),
        1 => (0..12_u32, fuse).prop_map(|(after, fuse)| Op::ArmFuse(after, fuse)),
    ]
}

proptest! {
    // Seeds of failing cases go where the unit tests put theirs; the case
    // count comes from PROPTEST_CASES.
    #![proptest_config(ProptestConfig {
        failure_persistence: Some(Box::new(FileFailurePersistence::Direct(
            "proptest-regressions/properties.txt",
        ))),
        ..ProptestConfig::default()
    })]

    /// I1 to I5 and I7 hold after every step of every sequence.
    #[test]
    fn invariants_hold(ops in vec(op(), 1..48)) {
        let mut machine = Machine::new();
        for op in &ops {
            machine.step(op)?;
        }
    }
}
