<!--
SPDX-FileCopyrightText: 2026-2027 Afri Blanck (@l5yth)
SPDX-License-Identifier: Apache-2.0
-->

# another-block-in-the-wal

An append-only, checksummed block replay log for Rust, with crash recovery.
Records go into one file through a five-call `Storage` trait; `flush`, or an optional background flusher, makes them durable.
A property-based state machine, three fuzz targets and six seeded bugs check the guarantees below.

## Guarantees

After any crash the crash model allows, `Log::open` succeeds and returns the records `R`:

- **Prefix (I1).** `R` is a prefix of the records appended: nothing is invented, reordered or replaced.
- **Durability (I2).** `R` holds every record that the last successful `flush` or `open` covered.
- **Idempotence (I3).** Opening the log again cuts nothing and returns `R` again.

Checked by the state machine `tests/machine/mod.rs`, run by `tests/properties.rs` and the fuzz target `ops`. The fuzz target `recover` checks I3 on arbitrary file images.

## Crash model

Bytes covered by a successful sync survive unchanged.
Each unsynced write is dropped, applied, torn, or replaced by random or stale bytes on its own, and each unsynced truncation is dropped or applied.

The simulator `SimStorage` (feature `sim`) models exactly these outcomes, random or stale bytes in a gap left under a later applied write, and a fuse that fails the k-th storage call from now with an I/O error or a crash; `src/sim/tests.rs` has one test for each.

## Format

Integers are little-endian.

```text
file   := header slot slot frame*
header := magic "BLOCKWAL" | version u16 = 1 | reserved u16 = 0 | base_index u64 | header_crc u32
slot   := frontier u64 | seq u32 | slot_crc u32               at offsets 24 and 40
frame  := kind u8 | len u32 | index u64 | crc u32 | payload    from offset 56
crc    := CRC32C(prev_crc || kind || len || index || payload)
kind   := 1 record | 2 open marker, whose payload is the epoch as u64
```

- The first frame chains to `header_crc`, every later frame to the frame before it.
- Every open appends an open marker with the next epoch and flushes it.
- The valid slot with the newer sequence holds the durable frontier. A fault below it fails `open`; a fault at or above it is cut (`log::tests::frontier_comes_from_the_newer_slot`, `log::tests::a_changed_synced_byte_fails_open`, `log::tests::faults_above_the_frontier_are_cut`, `log::tests::a_fault_past_an_unflushed_record_is_cut`).
- A data frame's `len` is checked against the cap, 16 MiB by default, and a marker's against its fixed 8 bytes, before anything is allocated (`codec::tests::data_over_cap_rejected_from_head_alone`, `codec::tests::marker_len_other_than_8_rejected`, `options::tests::defaults_match_spec`).

Byte vectors: `codec::tests::vector_header`, `vector_frontier_slot`, `vector_marker_frame`, `vector_data_frame`.

## Use

```rust
use another_block_in_the_wal::{FileStorage, Flusher, Log, Options};
use std::time::Duration;

let path = std::env::temp_dir().join("another-block-in-the-wal-readme.log");
let (mut log, _recovery) = Log::open(FileStorage::open(&path)?, Options::default())?;
let index = log.append(b"block 1")?;
log.flush()?;
assert_eq!(log.read(index)?, Some(b"block 1".to_vec()));

let flusher = Flusher::spawn(log, Duration::from_millis(10))?;
flusher.lock()?.append(b"block 2")?;
drop(flusher);
std::fs::remove_file(&path)?;
Ok::<(), Box<dyn std::error::Error>>(())
```

This example runs as a doctest under `cargo test`. API reference: `cargo doc --no-deps --all-features --open`.

## Tests and fuzzers

```sh
cargo test --all-features
PROPTEST_CASES=100000 cargo test --all-features --test properties
cargo llvm-cov --all-features --fail-under-lines 100
```

Fuzzing needs a nightly toolchain and cargo-fuzz:

```sh
rustup toolchain install nightly
cargo install --locked cargo-fuzz
cargo +nightly fuzz run decode -- -max_total_time=600 -malloc_limit_mb=64
cargo +nightly fuzz run recover -- -max_total_time=600 -malloc_limit_mb=64
cargo +nightly fuzz run ops -- -max_total_time=600 -malloc_limit_mb=64
```

Seed a bug, watch a test fail, revert it:

```sh
git apply seeded-bugs/4-flush-skips-sync.patch
PROPTEST_DISABLE_FAILURE_PERSISTENCE=1 PROPTEST_CASES=100000 cargo test --all-features --test properties
git apply -R seeded-bugs/4-flush-skips-sync.patch
```

`PROPTEST_DISABLE_FAILURE_PERSISTENCE=1` keeps the seeded bug's failing seed out of `proptest-regressions/`.
`DESIGN.md` section 6 lists the catching command and counterexample of all six bugs.

## Limits and non-goals

- One file, no pruning: the log grows until the disk is full. Only recovery in `open` shortens it, by cutting a faulty tail above the frontier (`log::tests::recovery_cuts_a_torn_tail`); `open` holds the one `truncate` call (`grep -n truncate src/log.rs`).
- Every open appends one open marker of 25 bytes (`log::tests::every_open_appends_a_synced_marker`).
- The offset table stays in memory: one 16-byte entry per record, plus the spare capacity of its `Vec` (`log::tests::an_offset_table_entry_takes_16_bytes`).
- One writer. `Flusher` runs the only thread (`grep -rlE 'std::thread|Mutex' src` lists only `src/flusher.rs` and its tests).
- A changed byte in a frame below the durable frontier makes `open` fail with that frame's offset; it is never repaired (`log::tests::a_changed_synced_byte_fails_open`).
- A damaged frontier slot falls back to the other slot (`log::tests::a_torn_newer_slot_falls_back_to_the_other`). With both slots damaged, `open` cuts at a damaged frame instead of failing (`log::tests::losing_both_slots_cuts_a_damaged_synced_frame`).
- After any I/O error, `append`, `flush` and `read` fail and `iter_from` yields only errors until the log is opened again (`log::tests::an_io_error_poisons_the_log`, `log::tests::a_read_error_poisons_the_log`, `log::tests::failed_flush_keeps_the_watermark_and_poisons`).
- Tested on Linux only: CI runs on `ubuntu-latest` (`grep -n runs-on .github/workflows/ci.yml`). `FileStorage` builds on Unix targets only (`grep -n os::unix src/storage.rs`).
- Non-goals: encryption, compression, authentication, performance claims.

## Role model

`block_replay_wal` in zksync-os-server: a RocksDB write-ahead log of recent block data, keyed by block number ([database design](https://matter-labs.github.io/zksync-os-server/latest/design/db.html)).
This crate fills the same role in one file with opaque payloads: a node appends each block before it applies the block to state, and replays the log after a restart.
It shares no code with zksync-os-server.

## Provenance

A work sample, built 4 to 6 December 2026 in eight hours of my own time.
Fable 5.2 drafted the handoff. Claude Code (Opus 5.5) wrote the code, the tests and the documents.
I chose the component, took decisions D1 to D3, and opened and merged every pull request.
Git records me as the author of every commit.

| Part | Origin | Where |
|---|---|---|
| Handoff: crash model, first format, invariants, seeded bugs | Fable 5.2, at my request | `replay-log-handoff.md` |
| Decisions D1 to D3, and the plan amended for D1 C and D2 C | me | `DESIGN.md` section 5 |
| Code, tests, fuzz targets, `README.md`, `DESIGN.md` | Claude Code (Opus 5.5) | pull requests 1 to 6 |
| Review, 5 rounds | Claude Code review agents (Opus 5.5) | not published |

Sources I read for the design: the log formats of LevelDB and RocksDB, the PostgreSQL wiki and LWN on fsync errors, the zksync-os-server database design page.

## License

Apache-2.0. See `LICENSES/Apache-2.0.txt`.
