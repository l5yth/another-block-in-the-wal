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

//! Fuzz target `ops`: structure-aware operation lists against the model.
//!
//! The fuzz input becomes up to 64 operations (opens, appends, flushes,
//! reopens, crashes, armed fuses), which drive the same model and the same
//! checks of invariants I1 to I5 and I7 as the property test.

#![no_main]

#[path = "../../tests/machine/mod.rs"]
mod machine;

use another_block_in_the_wal::Options;
use another_block_in_the_wal::sim::{Crash, Fuse, Gap, Outcome};
use arbitrary::{Result, Unstructured};
use libfuzzer_sys::fuzz_target;
use machine::{Machine, Op};

/// Payload cap of the harness, 4 KiB, so the allocation limit has meaning.
const OPTIONS: Options = Options {
    base_index: 7,
    max_payload: 4096,
};

/// Payloads that make identical and equal-length rewrites common, as in the
/// property test: most often one of four fixed payloads, otherwise 0 to 8
/// bytes over two symbols, and sometimes up to the cap of arbitrary bytes.
fn payload(input: &mut Unstructured) -> Result<Vec<u8>> {
    Ok(match input.int_in_range(0..=9)? {
        0..=5 => match input.int_in_range(0..=3)? {
            0 => Vec::new(),
            1 => b"a".to_vec(),
            2 => b"b".to_vec(),
            _ => b"ab".to_vec(),
        },
        6..=8 => {
            let len = input.int_in_range(0..=8)?;
            (0..len)
                .map(|_| Ok(if input.arbitrary()? { b'a' } else { b'b' }))
                .collect::<Result<_>>()?
        }
        _ => {
            let len = input.int_in_range(0..=4096)?;
            input.bytes(len.min(input.len()))?.to_vec()
        }
    })
}

/// One adversary outcome of the crash model.
fn outcome(input: &mut Unstructured) -> Result<Outcome> {
    Ok(match input.int_in_range(0..=4)? {
        0 => Outcome::Drop,
        1 => Outcome::Apply,
        2 => Outcome::Tear(input.arbitrary()?),
        3 => Outcome::Random(input.arbitrary()?),
        _ => Outcome::Stale,
    })
}

/// A crash: outcomes for up to eight pending operations, and a gap fill.
fn crash(input: &mut Unstructured) -> Result<Crash> {
    let count = input.int_in_range(0..=7)?;
    let outcomes = (0..count)
        .map(|_| outcome(input))
        .collect::<Result<Vec<_>>>()?;
    let gap = if input.arbitrary()? {
        Gap::Random(input.arbitrary()?)
    } else {
        Gap::Stale
    };
    Ok(Crash { outcomes, gap })
}

/// One operation, weighted like the property test's.
fn op(input: &mut Unstructured) -> Result<Op> {
    Ok(match input.int_in_range(0..=16)? {
        0..=1 => Op::Open,
        2..=9 => Op::Append(payload(input)?),
        10..=12 => Op::Flush,
        13 => Op::Reopen,
        14..=15 => Op::Crash(crash(input)?),
        _ => {
            let after = input.int_in_range(0..=11)?;
            let fuse = if input.arbitrary()? {
                Fuse::Error
            } else {
                Fuse::Crash(crash(input)?)
            };
            Op::ArmFuse(after, fuse)
        }
    })
}

fuzz_target!(|data: &[u8]| {
    let mut input = Unstructured::new(data);
    let mut machine = Machine::new(OPTIONS);
    for _ in 0..64 {
        let Ok(op) = op(&mut input) else { break };
        if let Err(broken) = machine.step(&op) {
            panic!("{broken}\nop: {op:?}");
        }
        if input.is_empty() {
            break;
        }
    }
});
