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

//! Fuzz target `recover`: an arbitrary file image into `Log::open`.
//!
//! Open may refuse the image, but never panics or allocates past the cap
//! (I6). When it opens, every recovered record reads back within the cap
//! (I6), opening again cuts nothing and returns the same records (I3), and
//! a record appended and flushed afterwards follows them after a reopen.

#![no_main]

use another_block_in_the_wal::sim::SimStorage;
use another_block_in_the_wal::{Error, Log, OpenError, Options, Storage};
use libfuzzer_sys::fuzz_target;

/// Payload cap of the harness, 4 KiB, so the allocation limit has meaning.
const OPTIONS: Options = Options {
    base_index: 7,
    max_payload: 4096,
};

/// The payloads of every record, each of which must read back.
fn payloads(log: &Log<SimStorage>) -> Vec<Vec<u8>> {
    log.iter_from(0)
        .map(|record| record.expect("I6: a recovered record reads back").payload)
        .collect()
}

fuzz_target!(|image: &[u8]| {
    let mut sim = SimStorage::new();
    sim.write_at(0, image)
        .expect("the image fits the simulated disk");
    sim.sync().expect("the simulated disk syncs");

    let mut log = match Log::open(sim.clone(), OPTIONS) {
        Ok((log, _)) => log,
        Err(OpenError::Io(error)) => panic!("an I/O error without a fault: {error}"),
        // A header, frontier or synced frame that does not verify: refused.
        Err(_) => return,
    };
    let records = payloads(&log);
    assert!(
        records.iter().all(|payload| payload.len() <= 4096),
        "I6: cap"
    );

    let (twin, recovery) = Log::open(sim.fork(), OPTIONS).expect("I3: opening again");
    assert_eq!(recovery.cut, 0, "I3: opening again cut bytes");
    assert_eq!(recovery.fault, None, "I3: opening again found a fault");
    assert_eq!(payloads(&twin), records, "I3: opening again changed R");

    let index = match log.append(b"after recovery") {
        Ok(index) => index,
        // A header whose base index leaves no room for another record.
        Err(Error::Full) => return,
        Err(error) => panic!("append after recovery: {error}"),
    };
    assert_eq!(index, log.base_index() + records.len() as u64, "I4");
    log.flush().expect("flush after recovery");
    drop(log);

    let (log, _) = Log::open(sim, OPTIONS).expect("reopen after append and flush");
    let mut expected = records;
    expected.push(b"after recovery".to_vec());
    assert_eq!(payloads(&log), expected, "I5 across a reopen");
});
