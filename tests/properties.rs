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

//! The property test of handoff section 8.1: random sequences of opens,
//! appends, flushes, reopens, crashes and armed fuses run against the model
//! in `tests/machine`, which checks invariants I1 to I5 and I7 after every
//! step.

mod machine;

use another_block_in_the_wal::Options;
use another_block_in_the_wal::sim::{Crash, Fuse, Gap, Outcome};
use machine::{Machine, Op};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::{FailurePersistence, FileFailurePersistence, TestCaseError};

/// Base index 7, so indices and positions differ, and a cap of 64 bytes.
const OPTIONS: Options = Options {
    base_index: 7,
    max_payload: 64,
};

/// Payloads that make identical and equal-length rewrites common, as
/// handoff 8.1 asks: most often one of four fixed payloads, otherwise 0 to
/// 8 bytes over two symbols, and sometimes up to 64 arbitrary bytes.
fn payload() -> impl Strategy<Value = Vec<u8>> {
    let pool = vec![Vec::new(), b"a".to_vec(), b"b".to_vec(), b"ab".to_vec()];
    prop_oneof![
        6 => prop::sample::select(pool),
        3 => vec(prop_oneof![Just(b'a'), Just(b'b')], 0..=8),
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

/// The default configuration, with the seeds of failing cases kept where
/// the unit tests keep theirs. The case count comes from PROPTEST_CASES, and
/// PROPTEST_DISABLE_FAILURE_PERSISTENCE turns the seed file off, as runs
/// against a seeded bug do.
fn config() -> ProptestConfig {
    let default = ProptestConfig::default();
    let persist = default.failure_persistence.is_some();
    let file = FileFailurePersistence::Direct("proptest-regressions/properties.txt");
    ProptestConfig {
        failure_persistence: persist.then(|| Box::new(file) as Box<dyn FailurePersistence>),
        ..default
    }
}

proptest! {
    #![proptest_config(config())]

    /// I1 to I5 and I7 hold after every step of every sequence.
    #[test]
    fn invariants_hold(ops in vec(op(), 1..48)) {
        let mut machine = Machine::new(OPTIONS);
        for op in &ops {
            machine.step(op).map_err(TestCaseError::fail)?;
        }
    }
}
