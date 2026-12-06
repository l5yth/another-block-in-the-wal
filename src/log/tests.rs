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

//! Unit tests for the log, one per behaviour of ACCEPTANCE C3 to C8, on the
//! crash simulator and once on a real file.
//!
//! Layout of a fresh log with base index 7: header at 0, slots at 24 and
//! 40, the first marker at 56 to 81. A record `abc` takes 20 bytes, `de` 19.

#![allow(clippy::arithmetic_side_effects)]

use crate::codec::{
    FrameError, HEADER_LEN, Header, HeaderError, Kind, SLOT_LEN, Slot, decode_frame, encode_frame,
};
use crate::sim::{Crash, Fuse, Gap, Outcome, SimStorage};
use crate::{Error, FileStorage, Log, OpenError, Options, Record, Recovery, Storage};
use std::path::{Path, PathBuf};
use std::{env, fs, process};

/// Base index 7 and a cap of 64 bytes.
const OPTIONS: Options = Options {
    base_index: 7,
    max_payload: 64,
};

/// Opens a log on `sim`.
fn open(sim: &SimStorage) -> (Log<SimStorage>, Recovery) {
    Log::open(sim.clone(), OPTIONS).unwrap()
}

/// The payloads of every record.
fn payloads<S: Storage>(log: &Log<S>) -> Vec<Vec<u8>> {
    log.iter_from(0)
        .map(|record| record.unwrap().payload)
        .collect()
}

/// A disk holding `bytes`, synced.
fn synced(bytes: &[u8]) -> SimStorage {
    let sim = SimStorage::new();
    poke(&sim, 0, bytes, true);
    sim
}

/// Writes `bytes` at `offset` behind the log's back, synced or not.
fn poke(sim: &SimStorage, offset: u64, bytes: &[u8], sync: bool) {
    let mut handle = sim.clone();
    handle.write_at(offset, bytes).unwrap();
    if sync {
        handle.sync().unwrap();
    }
}

/// Crashes `sim`, gaps filled with stale bytes.
fn crash(sim: &SimStorage, outcomes: &[Outcome]) {
    sim.crash(&Crash {
        outcomes: outcomes.to_vec(),
        gap: Gap::Stale,
    });
}

/// The stored frames after the slots: kind, index and payload.
fn frames(sim: &SimStorage) -> Vec<(Kind, u64, Vec<u8>)> {
    let image = sim.image();
    let header = Header::decode(image[..HEADER_LEN].try_into().unwrap()).unwrap();
    let (mut prev, mut index, mut at) = (header.crc(), header.base_index, 56);
    let mut found = Vec::new();
    while at < image.len() {
        let frame = decode_frame(&image[at..], prev, index, 64).unwrap();
        found.push((frame.head.kind, frame.head.index, frame.payload.to_vec()));
        if frame.head.kind == Kind::Data {
            index += 1;
        }
        prev = frame.head.crc;
        at += frame.head.frame_len() as usize;
    }
    found
}

/// The two frontier slots as stored.
fn slots(sim: &SimStorage) -> [Option<Slot>; 2] {
    let image = sim.image();
    [24, 40].map(|at| Slot::decode(image[at..at + SLOT_LEN].try_into().unwrap()))
}

/// A header with a valid CRC over any version and reserved value.
fn header_bytes(version: u16, reserved: u16) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"BLOCKWAL");
    bytes.extend_from_slice(&version.to_le_bytes());
    bytes.extend_from_slice(&reserved.to_le_bytes());
    bytes.extend_from_slice(&7_u64.to_le_bytes());
    let crc = crc32c::crc32c(&bytes);
    bytes.extend_from_slice(&crc.to_le_bytes());
    bytes
}

/// A log with `abc` and `de`, each flushed: slot 24 holds frontier 101
/// (sequence 2), slot 40 holds frontier 120 (sequence 3).
fn two_flushes() -> SimStorage {
    let sim = SimStorage::new();
    let (mut log, _) = open(&sim);
    log.append(b"abc").unwrap();
    log.flush().unwrap();
    log.append(b"de").unwrap();
    log.flush().unwrap();
    sim
}

/// C6: on a poisoned log that holds one record, at index 7, `append`,
/// `flush` and `read` fail, and `iter_from` yields only errors: one error
/// from index 0, and nothing from index 8, past the last record.
fn assert_poisoned(log: &mut Log<SimStorage>) {
    assert!(matches!(log.append(b"ghi"), Err(Error::Poisoned)));
    assert!(matches!(log.flush(), Err(Error::Poisoned)));
    assert!(matches!(log.read(7), Err(Error::Poisoned)));
    let items: Vec<_> = log.iter_from(0).collect();
    assert!(matches!(items.as_slice(), [Err(Error::Poisoned)]));
    assert_eq!(log.iter_from(8).count(), 0);
}

/// C3: empty storage gets a header, a frontier slot and the first marker.
#[test]
fn create_on_empty_storage() {
    let sim = SimStorage::new();
    let (log, recovery) = open(&sim);
    assert_eq!(
        recovery,
        Recovery {
            frames: 0,
            cut: 0,
            fault: None
        }
    );
    assert!(log.is_empty());
    assert_eq!((log.len(), log.durable_len(), log.base_index()), (0, 0, 7));
    assert_eq!(
        frames(&sim),
        [(Kind::Marker, 7, 1_u64.to_le_bytes().to_vec())]
    );
    let first = Slot {
        frontier: 81,
        seq: 1,
    };
    assert_eq!(slots(&sim), [None, Some(first)]);
    assert_eq!(sim.pending(), 0);
}

/// C3: storage no longer than a header without a valid one holds a torn
/// creation, and gets a new log.
#[test]
fn torn_creation_is_created_again() {
    for garbage in [&[0xaa; 10][..], &[0xaa; HEADER_LEN][..]] {
        let sim = synced(garbage);
        let (log, recovery) = open(&sim);
        assert!(log.is_empty());
        assert_eq!(recovery.frames, 0);
        assert_eq!(sim.image()[..HEADER_LEN], Header { base_index: 7 }.encode());
    }
}

/// C3: an invalid header on longer storage is a hard error, and nothing is
/// touched.
#[test]
fn invalid_header_on_longer_storage_fails() {
    let sim = synced(&[0xaa; 30]);
    let opened = Log::open(sim.clone(), OPTIONS);
    assert!(matches!(
        opened,
        Err(OpenError::Header(HeaderError::Invalid))
    ));
    assert_eq!(sim.image(), [0xaa; 30]);
}

/// C3: a verified header of another version, or with a nonzero reserved
/// field, is a hard error at any length: on storage of exactly a header and
/// on longer storage.
#[test]
fn unknown_version_or_reserved_fails_at_any_length() {
    for tail in [&[][..], &[0xaa; 40][..]] {
        let mut bytes = header_bytes(2, 0);
        bytes.extend_from_slice(tail);
        let opened = Log::open(synced(&bytes), OPTIONS);
        assert!(matches!(
            opened,
            Err(OpenError::Header(HeaderError::Version(2)))
        ));
        let mut bytes = header_bytes(1, 5);
        bytes.extend_from_slice(tail);
        let opened = Log::open(synced(&bytes), OPTIONS);
        assert!(matches!(
            opened,
            Err(OpenError::Header(HeaderError::Reserved(5)))
        ));
    }
}

/// Finding 1 (DESIGN.md section 6), the minimal counterexample of the M3
/// 100,000-case run: a creation whose sync fails leaves a header that reads
/// as valid but is not durable. The next open must make it durable before
/// writing past it, or a crash at any later step keeps the marker and loses
/// the header, and no open succeeds again.
#[test]
fn open_syncs_a_header_left_by_a_failed_creation() {
    let mut step = 0;
    loop {
        let sim = SimStorage::new();
        sim.arm_fuse(2, Fuse::Error);
        let failed = Log::open(sim.clone(), OPTIONS);
        assert!(matches!(failed, Err(OpenError::Io(_))));
        let crash = Crash {
            outcomes: vec![Outcome::Tear(0), Outcome::Apply],
            gap: Gap::Random(0),
        };
        sim.arm_fuse(step, Fuse::Crash(crash));
        let second = Log::open(sim.clone(), OPTIONS);
        if !sim.blown() {
            // The fuse lies past the last storage call of the second open.
            assert!(second.is_ok());
            break;
        }
        drop(second);
        let (log, _) =
            Log::open(sim, OPTIONS).unwrap_or_else(|error| panic!("crash at step {step}: {error}"));
        assert!(log.is_empty());
        step += 1;
    }
}

/// C3: a crash at any step of creation leaves either a torn creation or a
/// durable header, so the next open succeeds. The header is synced before
/// the first slot or marker is written.
#[test]
fn creation_survives_a_crash_at_every_step() {
    let mut steps = 0;
    loop {
        let sim = SimStorage::new();
        let crash = Crash {
            outcomes: vec![Outcome::Tear(5), Outcome::Apply, Outcome::Apply],
            gap: Gap::Stale,
        };
        sim.arm_fuse(steps, Fuse::Crash(crash));
        let first = Log::open(sim.clone(), OPTIONS);
        if !sim.blown() {
            // The fuse lies past the last storage call of creation.
            assert!(first.is_ok());
            break;
        }
        let step = steps;
        steps += 1;
        let durable = sim.durable();
        let header = durable
            .get(..HEADER_LEN)
            .map(|bytes| bytes.try_into().unwrap());
        assert!(
            durable.len() <= HEADER_LEN || Header::decode(header.unwrap()).is_ok(),
            "step {step}: more than a header became durable before the header"
        );
        let (log, _) =
            Log::open(sim, OPTIONS).unwrap_or_else(|error| panic!("step {step}: {error}"));
        assert!(log.is_empty());
    }
    assert!(steps >= 7, "creation makes at least seven storage calls");
}

/// Seeded bug 1 (DESIGN.md section 6): random search did not find an
/// unchained CRC, so this test builds the case by hand. The open marker of
/// the second run shifts its frames by 25 bytes; a first-run record 25
/// bytes longer than its rewrite cancels the shift, so a stale first-run
/// frame lands where the second run writes the record of the same index.
/// Only the chained CRC rejects it (I1).
#[test]
fn a_stale_frame_with_a_matching_index_is_rejected() {
    let sim = SimStorage::new();
    let (mut log, _) = open(&sim);
    log.append(&[b'a'; 33]).unwrap(); // index 7 at 81..131
    log.append(b"old").unwrap(); // index 8 at 131..151
    drop(log);
    crash(&sim, &[Outcome::Tear(5), Outcome::Apply]);
    let (mut log, recovery) = open(&sim); // cut at 81, marker at 81..106
    assert_eq!(recovery.cut, 70);
    log.append(&[b'x'; 8]).unwrap(); // index 7 at 106..131
    log.append(b"new").unwrap(); // index 8 at 131..151, where "old" was
    drop(log);
    crash(&sim, &[Outcome::Apply, Outcome::Stale]);
    let (log, _) = open(&sim);
    assert_eq!(
        payloads(&log),
        [vec![b'x'; 8]],
        "I1: a stale frame came back"
    );
}

/// C4: every open appends a marker with the next epoch and syncs it.
#[test]
fn every_open_appends_a_synced_marker() {
    let sim = SimStorage::new();
    for epoch in 1..=3_u64 {
        drop(open(&sim));
        assert_eq!(sim.pending(), 0);
        let markers: Vec<_> = frames(&sim)
            .into_iter()
            .map(|(kind, index, payload)| {
                (kind, index, u64::from_le_bytes(payload.try_into().unwrap()))
            })
            .collect();
        assert_eq!(markers.len() as u64, epoch);
        assert_eq!(markers.last(), Some(&(Kind::Marker, 7, epoch)));
    }
}

/// C5: a clean log reports nothing cut.
#[test]
fn recovery_reports_a_clean_open() {
    let sim = SimStorage::new();
    drop(open(&sim));
    let (_, recovery) = open(&sim);
    assert_eq!(
        recovery,
        Recovery {
            frames: 1,
            cut: 0,
            fault: None
        }
    );
}

/// C5, C8: a torn tail above the frontier is cut, inside the head or inside
/// the payload, and recovery says so.
#[test]
fn recovery_cuts_a_torn_tail() {
    for tear in [5, 19] {
        let sim = SimStorage::new();
        let (mut log, _) = open(&sim);
        log.append(b"abc").unwrap();
        log.flush().unwrap();
        log.append(b"def").unwrap();
        drop(log);
        crash(&sim, &[Outcome::Tear(tear)]);
        let (log, recovery) = open(&sim);
        let expected = Recovery {
            frames: 2,
            cut: u64::from(tear),
            fault: Some(FrameError::Truncated),
        };
        assert_eq!(recovery, expected);
        assert_eq!(payloads(&log), [b"abc"]);
    }
}

/// C8: other faults above the frontier are cut too: zeros, and a frame of
/// another chain.
#[test]
fn faults_above_the_frontier_are_cut() {
    let sim = SimStorage::new();
    let (mut log, _) = open(&sim);
    log.append(b"abc").unwrap();
    log.flush().unwrap();
    drop(log);
    poke(&sim, 101, &[0; 20], false);
    let (log, recovery) = open(&sim);
    assert_eq!(
        (recovery.cut, recovery.fault),
        (20, Some(FrameError::Kind(0)))
    );
    drop(log);

    let mut stray = Vec::new();
    encode_frame(&mut stray, 0xdead_beef, Kind::Data, 8, b"xyz", 64).unwrap();
    poke(&sim, 126, &stray, false);
    let (log, recovery) = open(&sim);
    assert_eq!((recovery.cut, recovery.fault), (20, Some(FrameError::Crc)));
    assert_eq!(payloads(&log), [b"abc"]);
}

/// C8: a fault above the frontier, not only at it, is cut. The frontier is
/// 101, where `de` starts, which no flush covered; the zeros behind `de`
/// are cut at 120, and `de` is kept.
#[test]
fn a_fault_past_an_unflushed_record_is_cut() {
    let sim = SimStorage::new();
    let (mut log, _) = open(&sim);
    log.append(b"abc").unwrap();
    log.flush().unwrap();
    log.append(b"de").unwrap();
    drop(log);
    let newest = Slot {
        frontier: 101,
        seq: 2,
    };
    assert_eq!(slots(&sim)[0], Some(newest));
    poke(&sim, 120, &[0; 20], false);
    let (log, recovery) = open(&sim);
    let expected = Recovery {
        frames: 3,
        cut: 20,
        fault: Some(FrameError::Kind(0)),
    };
    assert_eq!(recovery, expected);
    assert_eq!(payloads(&log), [b"abc".to_vec(), b"de".to_vec()]);
}

/// C6: an injected I/O error in `append` poisons the log: `append`,
/// `flush` and `read` fail and `iter_from` yields only errors until the
/// storage is opened again, and the reopened log keeps what was written.
#[test]
fn an_io_error_poisons_the_log() {
    let sim = SimStorage::new();
    let (mut log, _) = open(&sim);
    log.append(b"abc").unwrap();
    sim.arm_fuse(0, Fuse::Error);
    assert!(matches!(log.append(b"def"), Err(Error::Io(_))));
    assert_poisoned(&mut log);
    drop(log);
    let (log, _) = open(&sim);
    assert_eq!(payloads(&log), [b"abc"]);
}

/// C6: an I/O error in `read`, or in the read behind an item of
/// `iter_from`, poisons the log as well.
#[test]
fn a_read_error_poisons_the_log() {
    let sim = SimStorage::new();
    let (mut log, _) = open(&sim);
    log.append(b"abc").unwrap();
    sim.arm_fuse(0, Fuse::Error);
    assert!(matches!(log.read(7), Err(Error::Io(_))));
    assert_poisoned(&mut log);
    let sim = SimStorage::new();
    let (mut log, _) = open(&sim);
    log.append(b"abc").unwrap();
    sim.arm_fuse(0, Fuse::Error);
    let first = log.iter_from(0).next();
    assert!(matches!(first, Some(Err(Error::Io(_)))));
    assert_poisoned(&mut log);
}

/// C7: an appended record is pending until a flush, which syncs, writes the
/// older slot, syncs again, and advances the watermark.
#[test]
fn append_is_pending_until_flush() {
    let sim = SimStorage::new();
    let (mut log, _) = open(&sim);
    assert_eq!(log.append(b"abc").unwrap(), 7);
    assert_eq!(log.append(b"de").unwrap(), 8);
    assert_eq!((log.len(), log.durable_len()), (2, 0));
    log.flush().unwrap();
    assert_eq!(log.durable_len(), 2);
    let newest = Slot {
        frontier: 120,
        seq: 2,
    };
    let older = Slot {
        frontier: 81,
        seq: 1,
    };
    assert_eq!(slots(&sim), [Some(newest), Some(older)]);
    assert_eq!(sim.pending(), 0);
}

/// C7: a flush with nothing pending does no I/O.
#[test]
fn flush_with_nothing_pending_does_no_io() {
    let sim = SimStorage::new();
    let (mut log, _) = open(&sim);
    sim.arm_fuse(0, Fuse::Error);
    log.flush().unwrap();
    assert!(!sim.blown());
}

/// C7: a flush that fails at any of its three steps keeps the watermark and
/// poisons the log.
#[test]
fn failed_flush_keeps_the_watermark_and_poisons() {
    for step in 0..3 {
        let sim = SimStorage::new();
        let (mut log, _) = open(&sim);
        log.append(b"abc").unwrap();
        sim.arm_fuse(step, Fuse::Error);
        assert!(matches!(log.flush(), Err(Error::Io(_))), "step {step}");
        assert_eq!(log.durable_len(), 0);
        assert_poisoned(&mut log);
    }
}

/// C8: the frontier comes from the newer slot, so a fault between the two
/// frontiers fails open instead of being cut. Byte 118 belongs to the frame
/// at 101: under the older frontier, 101, that frame would be cut.
#[test]
fn frontier_comes_from_the_newer_slot() {
    let sim = two_flushes();
    let older = Slot {
        frontier: 101,
        seq: 2,
    };
    let newer = Slot {
        frontier: 120,
        seq: 3,
    };
    assert_eq!(slots(&sim), [Some(older), Some(newer)]);
    let (log, recovery) = open(&sim);
    assert_eq!(recovery.cut, 0);
    assert_eq!(payloads(&log), [b"abc".to_vec(), b"de".to_vec()]);

    let sim = two_flushes();
    poke(&sim, 118, b"X", true);
    let opened = Log::open(sim, OPTIONS);
    assert!(
        matches!(
            opened,
            Err(OpenError::Corrupt {
                offset: 101,
                fault: FrameError::Crc
            })
        ),
        "{opened:?}"
    );
}

/// C8: a damaged newer slot leaves the older one, and the frames above its
/// frontier still verify. The older frontier, 101, is the one in force: a
/// changed byte below it fails open, where no frontier at all would cut it.
#[test]
fn a_torn_newer_slot_falls_back_to_the_other() {
    let sim = two_flushes();
    poke(&sim, 40, &[0xff; SLOT_LEN], true);
    let (log, recovery) = open(&sim);
    assert_eq!((recovery.cut, recovery.fault), (0, None));
    assert_eq!(payloads(&log), [b"abc".to_vec(), b"de".to_vec()]);

    let sim = two_flushes();
    poke(&sim, 40, &[0xff; SLOT_LEN], true);
    poke(&sim, 98, b"X", true);
    let opened = Log::open(sim, OPTIONS);
    assert!(
        matches!(
            opened,
            Err(OpenError::Corrupt {
                offset: 81,
                fault: FrameError::Crc
            })
        ),
        "{opened:?}"
    );
}

/// DESIGN.md section 7: with both slots damaged no frontier is left, so a
/// changed byte in a synced frame is cut as a tail, as D2 A would cut it.
#[test]
fn losing_both_slots_cuts_a_damaged_synced_frame() {
    let sim = two_flushes();
    poke(&sim, 24, &[0xff; SLOT_LEN], true);
    poke(&sim, 40, &[0xff; SLOT_LEN], true);
    poke(&sim, 98, b"X", true);
    let (log, recovery) = open(&sim);
    assert_eq!((recovery.cut, recovery.fault), (39, Some(FrameError::Crc)));
    assert!(payloads(&log).is_empty());
}

/// DESIGN.md section 7: an entry of the offset table takes 16 bytes.
#[test]
fn an_offset_table_entry_takes_16_bytes() {
    assert_eq!(std::mem::size_of::<super::Entry>(), 16);
}

/// C8: a changed byte below the frontier fails open with its offset, and
/// nothing is cut.
#[test]
fn a_changed_synced_byte_fails_open() {
    for (offset, at) in [(81, 98), (101, 118)] {
        let sim = two_flushes();
        poke(&sim, at, b"X", true);
        let image = sim.image();
        let opened = Log::open(sim.clone(), OPTIONS);
        assert!(
            matches!(opened, Err(OpenError::Corrupt { offset: o, fault: FrameError::Crc }) if o == offset),
            "{opened:?}"
        );
        assert_eq!(sim.image(), image);
    }
}

/// C8: a frontier past the end of the storage, or inside the slots, fails
/// open.
#[test]
fn a_frontier_outside_the_frames_fails_open() {
    let sim = two_flushes();
    let mut handle = sim.clone();
    handle.truncate(110).unwrap();
    handle.sync().unwrap();
    let opened = Log::open(sim, OPTIONS);
    assert!(matches!(
        opened,
        Err(OpenError::Frontier {
            frontier: 120,
            len: 110
        })
    ));

    let sim = SimStorage::new();
    drop(open(&sim));
    let forged = Slot {
        frontier: 10,
        seq: 9,
    };
    poke(&sim, 24, &forged.encode(), true);
    let opened = Log::open(sim, OPTIONS);
    assert!(matches!(
        opened,
        Err(OpenError::Frontier {
            frontier: 10,
            len: 81
        })
    ));
}

/// Reads by index and iteration from an index.
#[test]
fn read_and_iterate() {
    let sim = SimStorage::new();
    let (mut log, _) = open(&sim);
    for payload in [b"a", b"b", b"c"] {
        log.append(payload).unwrap();
    }
    assert_eq!(log.read(7).unwrap(), Some(b"a".to_vec()));
    assert_eq!(log.read(9).unwrap(), Some(b"c".to_vec()));
    assert_eq!(log.read(6).unwrap(), None);
    assert_eq!(log.read(10).unwrap(), None);
    let tail: Vec<Record> = log.iter_from(8).map(Result::unwrap).collect();
    let expected = [
        Record {
            index: 8,
            payload: b"b".to_vec(),
        },
        Record {
            index: 9,
            payload: b"c".to_vec(),
        },
    ];
    assert_eq!(tail, expected);
    assert_eq!(log.iter_from(0).count(), 3);
    assert_eq!(log.iter_from(100).count(), 0);
}

/// A frame changed after it was written fails the read, without poisoning.
#[test]
fn a_changed_frame_fails_read() {
    let sim = SimStorage::new();
    let (mut log, _) = open(&sim);
    log.append(b"abc").unwrap();
    poke(&sim, 98, b"X", false);
    assert!(matches!(
        log.read(7),
        Err(Error::Corrupt {
            offset: 81,
            fault: FrameError::Crc
        })
    ));
    assert_eq!(log.append(b"d").unwrap(), 8);
}

/// A payload above the cap is refused, and the log goes on.
#[test]
fn too_large_is_refused_without_poison() {
    let sim = SimStorage::new();
    let (mut log, _) = open(&sim);
    assert!(matches!(
        log.append(&[0; 65]),
        Err(Error::TooLarge { len: 65, max: 64 })
    ));
    assert_eq!(log.append(&[0; 64]).unwrap(), 7);
}

/// The index after the last record must fit, for the next marker.
#[test]
fn index_space_runs_out() {
    let options = Options {
        base_index: u64::MAX - 1,
        max_payload: 64,
    };
    let (mut log, _) = Log::open(SimStorage::new(), options).unwrap();
    assert_eq!(log.append(b"last").unwrap(), u64::MAX - 1);
    assert!(matches!(log.append(b"none"), Err(Error::Full)));
}

/// An I/O error at any step of open, creation or recovery, is reported as
/// such.
#[test]
fn open_fails_on_io_errors() {
    let recovering = two_flushes();
    let (mut log, _) = open(&recovering);
    log.append(b"torn").unwrap();
    drop(log);
    crash(&recovering, &[Outcome::Tear(3)]);
    for (source, steps) in [(SimStorage::new(), 0..12), (recovering, 0..24)] {
        for step in steps {
            let sim = source.fork();
            sim.arm_fuse(step, Fuse::Error);
            match Log::open(sim, OPTIONS) {
                Ok(_) | Err(OpenError::Io(_)) => {}
                Err(other) => panic!("step {step}: {other}"),
            }
        }
    }
}

/// A fresh directory under the system temp dir, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    /// Makes an empty directory whose name holds the process id and `name`.
    fn new(name: &str) -> Self {
        let path =
            env::temp_dir().join(format!("another-block-in-the-wal-{}-{name}", process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    /// The directory.
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// ACCEPTANCE A5: a log on a real file keeps every flushed record across a
/// clean reopen.
#[test]
fn file_storage_reopen_keeps_every_record() {
    let dir = TempDir::new("log-reopen");
    let path = dir.path().join("log");
    let (mut log, recovery) = Log::open(FileStorage::open(&path).unwrap(), OPTIONS).unwrap();
    assert_eq!(recovery.frames, 0);
    for payload in [&b"block 1"[..], b"block 2", b""] {
        log.append(payload).unwrap();
    }
    log.flush().unwrap();
    drop(log);
    let (log, recovery) = Log::open(FileStorage::open(&path).unwrap(), OPTIONS).unwrap();
    let clean = Recovery {
        frames: 4,
        cut: 0,
        fault: None,
    };
    assert_eq!(recovery, clean);
    assert_eq!(
        payloads(&log),
        [b"block 1".to_vec(), b"block 2".to_vec(), Vec::new()]
    );
    assert_eq!(log.durable_len(), 3);
}
