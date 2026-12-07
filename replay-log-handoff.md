<!--
SPDX-FileCopyrightText: 2026-2027 Afri Blanck (@l5yth)
SPDX-License-Identifier: Apache-2.0
-->

# Handoff: block replay log

Audience: coding agent. Owner: Afri (l5yth). Written 2026-12-04.

## 0. Start here

1. Read this file to the end.
2. Ask the open questions in section 7. Wait for answers.
3. Build M0, M1, M2.
4. Ask decisions D1 and D2 (section 6). Wait.
5. Build M3, M4.
6. Ask decision D3. Build M5 only if D3 calls for it.
7. Build M6.

Stop after every milestone and report (section 13). Start the next one only on Afri's go.

## 1. Goal

Build a small Rust library: an append-only, checksummed block replay log with crash recovery.

It is application evidence for a node engineering role. It must show one storage component designed end to end and verified by property-based tests and fuzzing. Small, readable and correct beats featureful.

Role model: `block_replay_wal` in zksync-os-server. There a block enters the replay log before it reaches state, and restart recovery replays the log. This crate is an independent, file-backed design of that role. Read their docs for context. Copy no code.

Budget: two evenings for M0 to M4 and M6. The library stays small enough to read in one sitting: at most 600 lines outside tests and the simulator.

## 2. Rules for the agent

1. `~/.claude/CLAUDE.md` applies in full: REUSE headers, 100% coverage floor, complete API docs, rustfmt and clippy, file size limits, branch naming, no push, no PR, a suggested commit message after every unit of work.
2. Section 6 lists decisions that belong to Afri. Present the options, stop, wait. Do not choose. Record his answer and his reason in `DESIGN.md` in his words.
3. One milestone per branch (`l5y-log-<scope>`). Each milestone lands green alone.
4. A failing property or fuzz case is a finding. Classify the root cause first: implementation, test model, or spec. Then fix. Keep the minimal counterexample as a named regression test and commit `proptest-regressions/`. Log real findings in `DESIGN.md`. Invent none.
5. All I/O goes through the `Storage` trait. No `BufWriter`, no hidden buffering.
6. `#![forbid(unsafe_code)]`. Library code never panics: deny `unwrap_used`, `expect_used`, `panic`, `indexing_slicing` and `arithmetic_side_effects` outside tests.
7. Dependencies: one CRC32C crate. Dev: proptest. Fuzz: libfuzzer-sys, arbitrary. Anything else needs Afri's approval.
8. If time runs short, cut in this order: the CI file, the fuzz target `ops`, the stale adversary with seeded bugs 1 and 2. Keep the chained CRC and the open marker in the format regardless. Never cut the invariants.

## 3. Crash model

- Bytes covered by a successful `sync` survive unchanged.
- Each unsynced write is resolved independently by an adversary: dropped, applied, torn at any byte, replaced by random bytes, or replaced by stale bytes (whatever occupied that range earlier in the life of the file). Writes can therefore persist out of order.
- An unsynced truncation is dropped or applied.
- A gap left under a later applied write holds random or stale bytes.
- The adversary does not forge. A CRC is not a MAC.
- Out of model: damage to synced bytes (bit rot, lying disks). Decision D2 settles whether it is detected. It is never repaired.

## 4. Fixed design

### 4.1 Format (little-endian)

```
file   := header frame*
header := magic[8] version:u16 reserved:u16 base_index:u64 header_crc:u32
frame  := kind:u8 len:u32 index:u64 crc:u32 payload[len]
crc    := CRC32C(prev_crc || kind || len || index || payload)
          prev_crc of the first frame is header_crc
kind   := 1 data | 2 open marker (payload: epoch as u64)
```

- `kind` is never 0, so a zero-filled region never parses.
- Data indices are contiguous from `base_index`. A marker carries the next data index and consumes none.
- `len` is checked against `max_payload` (default 16 MiB) before any allocation.
- The CRC is chained, so a stale frame cannot follow a different predecessor.
- Every `open` appends an open marker with `epoch = last epoch + 1` and syncs it before returning. Each run of the process thus starts a chain no earlier run produced, even when it rewrites identical payloads. The same sync makes the recovery cut durable.
- An unknown `version` is a hard error. A format change takes a new version number. Numbers are never reused.

Alternatives to the open marker, to be weighed in `DESIGN.md`: a new log file per open, as LevelDB does, or a log number in every record, as RocksDB's recyclable record format does.

### 4.2 Behaviour

- **Creation.** Write the header, sync, then continue as a normal open. If storage is no longer than a header and the header is invalid, treat it as a torn creation and start over. An invalid header on longer storage is a hard error.
- **Recovery.** Scan from the header with a bounded buffer. Validate every frame. Rebuild the in-memory offset table. Apply policy D2 at the first fault. Return a `Recovery` value: frames kept, bytes cut, kind of fault.
- **Poison.** After any I/O error the log refuses every further call until it is reopened. A failed fsync cannot be retried safely.
- **Concurrency.** Single writer, `&mut self`, no threads.

### 4.3 Shape of the API (indicative, D1 changes it)

```rust
pub trait Storage {
    fn len(&self) -> io::Result<u64>;
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()>;
    fn truncate(&mut self, len: u64) -> io::Result<()>;
    fn sync(&mut self) -> io::Result<()>;
}

impl<S: Storage> Log<S> {
    pub fn open(storage: S, options: Options) -> Result<(Self, Recovery), OpenError>;
    pub fn append(&mut self, payload: &[u8]) -> Result<u64, Error>;
    pub fn sync(&mut self) -> Result<(), Error>;
    pub fn len(&self) -> u64;
    pub fn durable_len(&self) -> u64;
    pub fn read(&self, index: u64) -> Result<Option<Vec<u8>>, Error>;
    pub fn iter_from(&self, index: u64) -> impl Iterator<Item = Result<Record, Error>> + '_;
}
```

- `FileStorage`: `std::fs`, `sync_data`, fsync of the parent directory on creation. Keep it a thin pass-through so it reaches full line coverage without fault injection. Linux is the tested platform.
- `SimStorage` (feature `sim`): a durable image, an ordered list of pending operations, a ghost image of bytes cut off by truncation, and a fuse that fails the k-th operation from now. `sync` applies the pending list. `crash(choices)` resolves each pending operation as section 3 allows.

## 5. Invariants

`A` is the list of payloads appended so far. `s` is how many of them the last successful sync covered. After any modelled crash, `open` succeeds and returns the list `R`.

| # | Name | Statement |
|---|---|---|
| I1 | Prefix | `R` is a prefix of `A`. |
| I2 | Durability | `R` holds at least `s` records. |
| I3 | Idempotence | Closing and opening again cuts nothing and returns `R`. |
| I4 | Continuity | Appends continue at index `len(R)`. I1 to I3 hold across any number of crash cycles, with `A` reset to `R` after each. |
| I5 | Read-back | Without a crash, iteration from the base index returns exactly `A`. |
| I6 | Total decoder | For arbitrary bytes, frame decoding and `open` never panic and never allocate past the cap. A frame is accepted only if kind, length, index and chained CRC all verify. An accepted frame re-encodes to the same bytes. |
| I7 | Poison | After an injected I/O error every call fails, and a reopen still satisfies I1 and I2. |

A successful `open` ends with a sync. The test model therefore sets `s` to `len(R)` after every open.

## 6. Decisions for Afri

Ask D1 and D2 before M3. Ask D3 before M5.

### D1. Sync policy

| Option | Contract | Cost |
|---|---|---|
| A. Sync per append | `append` returns only when the record is durable. | One fsync per record. |
| B. Explicit sync | A record is durable when a later `sync` returns. The caller batches. | Two-state API. `s` trails `len(A)`. |
| C. Background flush with a durable watermark | Closest to the async persistence of the role model. | Threads and more states. Beyond the budget. |

### D2. Recovery policy at the first fault

Prior art: the RocksDB WAL recovery modes.

| Option | Rule | Consequence |
|---|---|---|
| A. Point in time | Cut at the first fault, always. | Always starts under the crash model. Rot in synced bytes silently drops synced records. |
| B. Strict tail | Cut only when the fault lies in the last frame of the file. Otherwise fail. | Detects damage in the middle of the log. Out-of-order persistence can leave a valid frame after a fault, so it either refuses to start after an honest crash or needs a weaker crash model. It also needs a definition of "last frame" that survives a garbage length field. |
| C. Durable frontier | Persist the synced length. Faults below it fail. Faults above it are cut. | Separates rot from tail. One more durable write per sync, plus its own crash proof. |

The choice changes the `OpenError` variants, the adversary the tests may use, and whether "`open` succeeds after any modelled crash" holds as stated.

### D3. Growth and pruning

| Option | Rule | Cost |
|---|---|---|
| A. One file, no pruning | Growth is a documented limit. | Within budget. |
| B. One file, prune by rewrite and atomic rename | Each prune costs in proportion to live data. | Rename and directory sync in `Storage` and `SimStorage`. About half an evening. |
| C. Segments, prune by deleting whole segments | Cheap prune. Needs rotation rules. | Directory-level simulator. About one evening. |

## 7. Open questions

Ask once, at the start.

1. Crate and repository name. Working name: `replay-log`.
2. License as an SPDX identifier, for REUSE.
3. CI host: GitHub Actions, Codeberg, or none.

Defaults unless told otherwise: latest stable Rust, edition 2024, nightly only for cargo-fuzz.

## 8. Milestones

| # | Scope | Tests | Accept when |
|---|---|---|---|
| M0 | Crate skeleton, lint wall, REUSE, CI file. | None. | The section 9 commands pass on the empty crate. |
| M1 | Frame and header codec, error type, limits. Pure, no I/O. | Unit vectors. Proptest round trip and I6 per frame. Fuzz target `decode`. | 100% line coverage. 5 minutes of fuzzing without a finding. |
| M2 | `Storage`, `FileStorage`, `SimStorage`. | One unit test per adversary outcome: drop, apply, tear, random, stale, reorder, dropped truncation, fuse. `FileStorage` on a temp dir. | Every outcome has a test that names it. |
| M3 | `Log`: create, recover, append, sync, read, iterate, poison. | Proptest state machine in `tests/properties.rs` (8.1). File-backed reopen test. | The default run passes. One run with `PROPTEST_CASES=100000` passes. |
| M4 | Fuzz targets `recover` and `ops`. Seeded bugs (8.2). | `recover`: an arbitrary file image into `open`, then I3 and I6, then append, sync, reopen. `ops`: structure-aware operation lists against the model. Harnesses set `max_payload` to 4 KiB so the allocation limit has meaning. | 10 minutes per target without a finding. Every finding has a regression test. Every seeded bug is accounted for as 8.2 requires. |
| M5 | Pruning, only if D3 is B or C. | Specified in a follow-up handoff after D3. | Not defined here. |
| M6 | `README.md`, `DESIGN.md`. | Doc build. | The section 10 contents are present. No claim stands without a test or a command behind it. |

### 8.1 State machine for M3

- Storage starts empty. The first `open` is an operation like any other, so the fuse can blow inside it.
- Operations: `Open`, `Append(bytes)`, `Sync`, `Reopen` (clean: pending writes stay pending), `Crash(choices)`, `ArmFuse(k, crash | error)`.
- Model: a `Vec` of payloads and the synced count.
- After every step assert I1 to I5 and I7.
- Payload lengths: mostly 0 to 8 bytes over a two-symbol alphabet, sometimes up to 64 bytes. Equal-length and identical rewrites must be common.
- Do not hard-code the case count.

### 8.2 Seeded bugs

Apply one at a time. Confirm a property fails. Record the minimal counterexample in `DESIGN.md`. Revert.

| # | Bug | Expected failure |
|---|---|---|
| 1 | CRC not chained. | I1: a stale frame is accepted after a different frame. |
| 2 | No open marker. | I1: a stale successor is accepted after an identical rewrite. |
| 3 | Recovery leaves the faulty tail in place and appends after it. | I2: a synced record is lost on the next recovery. |
| 4 | `sync` does not reach storage. | I2. |
| 5 | Header and first marker written under one sync. | `open` fails after a crash during creation. |
| 6 | Poison flag not set after a failed sync. | I7. |

Each bug must be caught by the 100,000-case property run or by 10 minutes of the `ops` fuzz target. If both miss one, write a directed test that catches it and record in `DESIGN.md` that random search missed it and why. Bug 1 needs a stale frame to land on a frame boundary and is the likely candidate. A miss on bugs 3 to 6 means the generator is too weak: fix the generator.

## 9. Commands that must pass

```sh
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
cargo llvm-cov --all-features --fail-under-lines 100
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features
reuse lint
PROPTEST_CASES=100000 cargo test --all-features --test properties            # from M3
cargo +nightly fuzz run <target> -- -max_total_time=600 -malloc_limit_mb=64  # from M4, per target
```

CI runs the first six and a 60 second smoke run per fuzz target.

## 10. Documents

`README.md`:

- what it is, in three lines
- guarantees I1 to I3 in plain words
- the crash model in two sentences
- the format
- how to run the tests and the fuzzers
- limits and non-goals
- relation to the role model
- a provenance section left empty for Afri

`DESIGN.md`:

1. Problem and role model
2. Crash model
3. Format, with reasons and rejected alternatives
4. Invariants
5. Decisions D1 to D3, in Afri's words
6. What the tests found: real findings, then the seeded bugs with their counterexamples
7. Non-goals and known limits (unbounded growth under D3 A, one marker frame per start, offset table held in memory)
8. Next steps

## 11. Non-goals

- Concurrency and multi-process locking
- Authentication, encryption, compression
- Repair of damaged synced bytes
- Performance claims
- Platforms other than Linux

## 12. After M6, in this order

1. Range sync over the same frame codec: `GetRange{from, max}` answered with at most N frames. Property: under arbitrary splits, duplicates and disconnects, the follower's log is a prefix of the leader's durable log. Fuzz the wire decoder.
2. `cargo mutants`: no missed mutant without a written reason.
3. A `kill -9` smoke test against `FileStorage`.

## 13. Report after each milestone

- What landed
- Output of the section 9 commands
- Findings, with counterexamples
- Open issues
- Suggested commit message

## References

- zksync-os-server developer docs: https://matter-labs.github.io/zksync-os-server/latest/
- RocksDB WAL recovery modes: https://github.com/facebook/rocksdb/wiki/WAL-Recovery-Modes
- RocksDB `db/log_format.h`: record type 0 is reserved for preallocated space, and recyclable records carry a log number
- PostgreSQL wiki on fsync errors: https://wiki.postgresql.org/wiki/Fsync_Errors
- LWN, "PostgreSQL's fsync() surprise": https://lwn.net/Articles/752063/
