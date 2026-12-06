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

//! Unit tests for [`SimStorage`](super::SimStorage): one test per adversary
//! outcome of the crash model, named after it.

use super::{Crash, Fuse, Gap, Outcome, SimStorage, random};
use crate::Storage;
use std::io;

/// A disk holding `bytes`, synced.
fn synced(bytes: &[u8]) -> SimStorage {
    let mut sim = SimStorage::new();
    sim.write_at(0, bytes).unwrap();
    sim.sync().unwrap();
    sim
}

/// Crashes `sim` with these outcomes and gap fill.
fn crash(sim: &SimStorage, outcomes: &[Outcome], gap: Gap) {
    sim.crash(&Crash {
        outcomes: outcomes.to_vec(),
        gap,
    });
}

/// Drop: an unsynced write never reaches the disk.
#[test]
fn outcome_drop() {
    let mut sim = synced(b"abcd");
    sim.write_at(4, b"efgh").unwrap();
    assert_eq!(sim.image(), b"abcdefgh");
    assert_eq!(sim.durable(), b"abcd");
    assert_eq!(sim.pending(), 1);
    crash(&sim, &[Outcome::Drop], Gap::Stale);
    assert_eq!(sim.image(), b"abcd");
    assert_eq!(sim.pending(), 0);
}

/// Apply: an unsynced write reaches the disk in full.
#[test]
fn outcome_apply() {
    let mut sim = synced(b"abcd");
    sim.write_at(4, b"efgh").unwrap();
    crash(&sim, &[Outcome::Apply], Gap::Stale);
    assert_eq!(sim.image(), b"abcdefgh");
    assert_eq!(sim.durable(), b"abcdefgh");
}

/// Tear: a write persists up to a byte, a prefix of `n` modulo its length.
#[test]
fn outcome_tear() {
    let mut sim = synced(b"abcd");
    sim.write_at(4, b"efgh").unwrap();
    crash(&sim, &[Outcome::Tear(7)], Gap::Stale);
    assert_eq!(sim.image(), b"abcdefg");

    sim.write_at(7, b"hijk").unwrap();
    crash(&sim, &[Outcome::Tear(4)], Gap::Stale);
    assert_eq!(sim.image(), b"abcdefg");
}

/// Random: a write's range holds pseudo-random bytes, the same for the same
/// seed.
#[test]
fn outcome_random() {
    let mut sim = synced(b"abcd");
    sim.write_at(4, b"efgh").unwrap();
    crash(&sim, &[Outcome::Random(9)], Gap::Stale);
    let image = sim.image();
    assert_eq!(&image[..4], b"abcd");
    assert_eq!(&image[4..], random(9, 4));
    assert_ne!(&image[4..], b"efgh");
    assert_eq!(random(9, 4), random(9, 4));
}

/// Stale: a write's range holds what it held earlier in the life of the
/// file, here bytes a truncation had cut off.
#[test]
fn outcome_stale() {
    let mut sim = synced(b"abcdefgh");
    sim.truncate(4).unwrap();
    sim.sync().unwrap();
    assert_eq!(sim.durable(), b"abcd");
    sim.write_at(4, b"WXYZ").unwrap();
    crash(&sim, &[Outcome::Stale], Gap::Stale);
    assert_eq!(sim.image(), b"abcdefgh");
}

/// Stale bytes are what the range held when the write was issued, an
/// earlier pending write to it included: dropping that earlier write and
/// making the later one stale leaves the image that applying the earlier
/// write and dropping the later one leaves (DESIGN.md section 2).
#[test]
fn stale_bytes_include_an_earlier_pending_write() {
    let images = [
        [Outcome::Drop, Outcome::Stale],
        [Outcome::Apply, Outcome::Drop],
    ]
    .map(|outcomes| {
        let mut sim = SimStorage::new();
        sim.write_at(0, b"aaaa").unwrap();
        sim.write_at(0, b"bbbb").unwrap();
        crash(&sim, &outcomes, Gap::Stale);
        sim.image()
    });
    assert_eq!(images, [b"aaaa".to_vec(), b"aaaa".to_vec()]);
}

/// Stale bytes reach one write back: after two synced writes to a range, a
/// stale third write brings back the second, never the first, although the
/// range held it earlier in the life of the file (DESIGN.md section 7).
#[test]
fn stale_bytes_reach_one_write_back() {
    let mut sim = synced(b"aaaa");
    sim.write_at(0, b"bbbb").unwrap();
    sim.sync().unwrap();
    sim.write_at(0, b"cccc").unwrap();
    crash(&sim, &[Outcome::Stale], Gap::Stale);
    assert_eq!(sim.image(), b"bbbb");
}

/// Reorder: a later write persists while an earlier one is dropped.
#[test]
fn outcome_reorder() {
    let mut sim = SimStorage::new();
    sim.write_at(0, b"aaaa").unwrap();
    sim.write_at(4, b"bbbb").unwrap();
    crash(&sim, &[Outcome::Drop, Outcome::Apply], Gap::Stale);
    assert_eq!(sim.image(), b"\0\0\0\0bbbb");
}

/// Gap: the range under a persisted write that the dropped write before it
/// would have filled holds random or stale bytes.
#[test]
fn outcome_gap() {
    let mut sim = SimStorage::new();
    sim.write_at(0, b"aaaa").unwrap();
    sim.write_at(4, b"bbbb").unwrap();
    crash(&sim, &[Outcome::Drop, Outcome::Apply], Gap::Random(5));
    let image = sim.image();
    assert_eq!(&image[..4], random(5, 4));
    assert_eq!(&image[4..], b"bbbb");

    let mut sim = synced(b"abcdefgh");
    sim.truncate(0).unwrap();
    sim.sync().unwrap();
    sim.write_at(0, b"1111").unwrap();
    sim.write_at(4, b"2222").unwrap();
    crash(&sim, &[Outcome::Drop, Outcome::Apply], Gap::Stale);
    assert_eq!(sim.image(), b"abcd2222");
}

/// Dropped truncation: an unsynced cut never happened.
#[test]
fn outcome_dropped_truncation() {
    let mut sim = synced(b"abcdefgh");
    sim.truncate(4).unwrap();
    assert_eq!(sim.image(), b"abcd");
    crash(&sim, &[Outcome::Drop], Gap::Stale);
    assert_eq!(sim.image(), b"abcdefgh");
}

/// Applied truncation: an unsynced cut or extension persists; every outcome
/// but drop applies it.
#[test]
fn outcome_applied_truncation() {
    let mut sim = synced(b"abcdefgh");
    sim.truncate(4).unwrap();
    crash(&sim, &[Outcome::Apply], Gap::Stale);
    assert_eq!(sim.image(), b"abcd");

    sim.truncate(6).unwrap();
    assert_eq!(sim.image(), b"abcd\0\0");
    crash(&sim, &[Outcome::Tear(1)], Gap::Stale);
    assert_eq!(sim.image(), b"abcd\0\0");
}

/// Fuse: the k-th operation from now fails, with an error and no effect, or
/// with a crash of the disk.
#[test]
fn outcome_fuse() {
    let mut sim = synced(b"ab");
    sim.arm_fuse(1, Fuse::Error);
    assert!(!sim.blown());
    assert_eq!(sim.len().unwrap(), 2);
    let error = sim.write_at(2, b"cd").unwrap_err();
    assert_eq!(error.to_string(), "injected I/O error");
    assert!(sim.blown());
    assert_eq!(sim.image(), b"ab");
    assert_eq!(sim.pending(), 0);
    assert_eq!(sim.len().unwrap(), 2);

    sim.write_at(2, b"cd").unwrap();
    sim.arm_fuse(
        0,
        Fuse::Crash(Crash {
            outcomes: vec![Outcome::Apply, Outcome::Drop],
            gap: Gap::Stale,
        }),
    );
    assert!(!sim.blown());
    let error = sim.write_at(4, b"ef").unwrap_err();
    assert_eq!(error.to_string(), "simulated crash");
    assert!(sim.blown());
    assert_eq!(sim.image(), b"abcd");
    assert_eq!(sim.durable(), b"abcd");
    assert_eq!(sim.pending(), 0);

    sim.arm_fuse(0, Fuse::Error);
    assert!(sim.read_at(0, &mut [0; 1]).is_err());
    sim.arm_fuse(0, Fuse::Error);
    assert!(sim.sync().is_err());
    sim.arm_fuse(0, Fuse::Error);
    assert!(sim.truncate(0).is_err());
    assert_eq!(sim.image(), b"abcd");
}

/// Reads see every issued operation, and a write past the end leaves a hole
/// of zeros.
#[test]
fn reads_see_every_issued_operation() {
    let mut sim = SimStorage::new();
    assert_eq!(sim.len().unwrap(), 0);
    sim.write_at(2, b"cd").unwrap();
    assert_eq!(sim.len().unwrap(), 4);
    let mut buf = [9; 4];
    sim.read_at(0, &mut buf).unwrap();
    assert_eq!(buf, [0, 0, b'c', b'd']);
    let past_end = sim.read_at(3, &mut [0; 2]).unwrap_err();
    assert_eq!(past_end.kind(), io::ErrorKind::UnexpectedEof);
}

/// After a sync, a crash that drops everything changes nothing.
#[test]
fn sync_makes_pending_durable() {
    let mut sim = SimStorage::new();
    sim.write_at(0, b"abc").unwrap();
    sim.truncate(2).unwrap();
    sim.sync().unwrap();
    assert_eq!(sim.pending(), 0);
    crash(&sim, &[], Gap::Stale);
    assert_eq!(sim.image(), b"ab");
}

/// A failed sync has no effect: the pending writes stay pending, and a later
/// sync may still make them durable (DESIGN.md sections 2 and 7).
#[test]
fn failed_sync_leaves_writes_pending() {
    let mut sim = SimStorage::new();
    sim.write_at(0, b"abc").unwrap();
    sim.arm_fuse(0, Fuse::Error);
    assert!(sim.sync().is_err());
    assert_eq!((sim.pending(), sim.durable()), (1, Vec::new()));
    sim.sync().unwrap();
    assert_eq!((sim.pending(), sim.durable()), (0, b"abc".to_vec()));
}

/// Offsets past the simulated disk fail instead of exhausting memory.
#[test]
fn span_beyond_the_disk_fails() {
    let mut sim = SimStorage::new();
    assert!(sim.write_at(u64::MAX, b"x").is_err());
    assert!(sim.truncate(u64::MAX).is_err());
    assert!(sim.read_at(1 << 31, &mut [0; 1]).is_err());
    assert_eq!(sim.pending(), 0);
}

/// Clones share one disk, so a test can crash the disk under a log.
#[test]
fn clones_share_one_disk() {
    let sim = SimStorage::new();
    let mut handle = sim.clone();
    handle.write_at(0, b"x").unwrap();
    assert_eq!(sim.image(), b"x");
    crash(&sim, &[Outcome::Drop], Gap::Stale);
    assert_eq!(handle.image(), b"");
}

/// A fork copies the disk, pending operations included, but not the fuse,
/// and the two disks go their own ways.
#[test]
fn fork_is_independent() {
    let mut sim = synced(b"ab");
    sim.write_at(2, b"cd").unwrap();
    sim.arm_fuse(0, Fuse::Error);
    let mut fork = sim.fork();
    assert_eq!(
        (fork.image(), fork.durable(), fork.pending()),
        (b"abcd".to_vec(), b"ab".to_vec(), 1)
    );
    fork.write_at(4, b"ef").unwrap();
    assert!(!fork.blown());
    assert_eq!(sim.image(), b"abcd");
    crash(&fork, &[Outcome::Apply, Outcome::Drop], Gap::Stale);
    assert_eq!(fork.image(), b"abcd");
    assert!(sim.len().is_err());
}
