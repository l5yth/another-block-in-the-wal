<!--
SPDX-FileCopyrightText: 2026-2027 Afri Blanck (@l5yth)
SPDX-License-Identifier: Apache-2.0
-->

# Design of another-block-in-the-wal

`README.md` says what the crate does. This document says why it is built
the way it is, and what the tests found.

## 1. Problem and role model

A node that executes blocks keeps a replay log: each block enters the log
before the node applies it to state, and after a restart the node replays
the log to rebuild what the crash took. The log decides which blocks
survive a crash and in what order, so it has to get both exactly right.
This crate does that for one file under a stated crash model, and checks
it with a property-based state machine, three fuzz targets and six seeded
bugs.

The role model is `block_replay_wal` in zksync-os-server: one of its
RocksDB databases, a "Write-ahead log containing recent block data", which
keeps per block number the block output hash, the block context, the last
processed L1 transaction id, the transactions and the node version
([database design](https://matter-labs.github.io/zksync-os-server/latest/design/db.html)).
The pages read for this design say nothing about its write ordering, its
replay range or its pruning, so this document claims nothing about them.
This crate is an independent, file-backed design of the same role. Its
records are opaque payloads, so the node decides what a block record holds,
and it shares no code with zksync-os-server.

## 2. Crash model

- Bytes covered by a successful sync survive unchanged.
- Each unsynced write is resolved on its own: dropped, applied, torn after
  any byte, replaced by random bytes, or replaced by stale bytes, whatever
  the range held before the write. Writes can therefore persist out of
  order.
- An unsynced truncation is dropped or applied.
- A gap under a later applied write holds random or stale bytes.
- The adversary does not forge: random bytes come from a seed, and a CRC is
  not a MAC.
- Out of model: damage to synced bytes (bit rot, lying disks). Decision D2
  makes it detected, never repaired.

`SimStorage` (feature `sim`) implements exactly this. A crash is a value:
one `Outcome` per pending operation (`Drop`, `Apply`, `Tear(n)`,
`Random(seed)`, `Stale`) and one `Gap` fill, so proptest can shrink it and a
seed replays it. Stale bytes are what the range held just before the write
was issued: the current bytes, an earlier pending write to the range
included, else bytes a truncation cut off, else zeros. A dropped write can
thus come back as the stale bytes of a later write to the same range; the
image is the one that applying the earlier write and dropping the later one
leaves, an outcome the model allows anyway
(`sim::tests::stale_bytes_include_an_earlier_pending_write`). A fuse
fails the k-th storage call from now, either with an I/O error that has no
effect or with a crash of the disk. Every outcome has a test named after it
in `src/sim/tests.rs`.

One choice inside the model: a failed sync has no effect, so the pending
writes stay pending and a later sync may still persist them. Real kernels
can drop dirty pages after a failed fsync while reads keep serving them
([PostgreSQL wiki](https://wiki.postgresql.org/wiki/Fsync_Errors),
[LWN](https://lwn.net/Articles/752063/)), and the simulator does not model
that. The log does what a process can: after any I/O error, `append`,
`flush` and `read` fail and `iter_from` yields only errors until it is
opened again (`log::tests::an_io_error_poisons_the_log`,
`log::tests::a_read_error_poisons_the_log`,
`log::tests::failed_flush_keeps_the_watermark_and_poisons`;
`sim::tests::failed_sync_leaves_writes_pending` pins the simulator's side).
Section 7 states what is left.

## 3. Format

```text
file   := header slot slot frame*
header := magic[8] version:u16 reserved:u16 base_index:u64 header_crc:u32
slot   := frontier:u64 seq:u32 slot_crc:u32
frame  := kind:u8 len:u32 index:u64 crc:u32 payload[len]
crc    := CRC32C(prev_crc || kind || len || index || payload)
```

Integers are little-endian. The header takes bytes 0 to 24, the slots 24 to
56, and frames start at 56. The tests `codec::tests::vector_*` pin every
layout with bytes computed by a second, independent CRC32C implementation.

**Header.** The magic `BLOCKWAL`, a version, a reserved field, the index of
the first record, and the CRC of those 20 bytes. Decoding checks magic, then
CRC, then version, then reserved. A torn header therefore reads as invalid
and never as another version, which keeps the torn-creation rule reachable:
storage no longer than a header without a valid one is created again. The
price is a rule for every future version: magic, version, reserved, base
index and header CRC keep their offsets, so a header of an unknown version
still verifies and is reported as unknown
(`codec::tests::header_torn_is_invalid`,
`codec::tests::header_unknown_version_is_reported`). The header is written
once, synced alone, and never rewritten, and an open that finds a header
syncs it before writing past it (finding 1 in section 6).

**Frames.** `kind` is never 0, so a zero-filled region never parses
(`codec::tests::kind_zero_rejected`); RocksDB reserves record type 0 for
preallocated space for the same reason. A data frame's `len` is checked
against the cap, a marker's against its fixed 8 bytes, from the 17-byte
head alone, before the payload is read or allocated
(`codec::tests::data_over_cap_rejected_from_head_alone`,
`codec::tests::marker_len_other_than_8_rejected`, and the fuzz
targets with a 4 KiB cap under `-malloc_limit_mb=64`). `index` keeps record
indices contiguous from the base index. The CRC is chained: it covers the
CRC of the frame before, so a frame verifies only behind the predecessor it
was written after (`codec::tests::crc_chain_rejects_other_predecessor`).

**Open marker.** Every open appends a frame of kind 2, whose payload is the
next epoch and whose index is the next record index, and flushes it. A run
therefore starts a chain that no earlier run produced, even when it rewrites
identical payloads at identical offsets, and the same flush makes the
recovery cut durable. Without the marker, a stale frame of an earlier run
verifies after an identical rewrite: seeded bug 2 in section 6. The marker
costs 25 bytes per open.

Two alternatives to the marker were weighed:

- *A new log file per open*, as LevelDB does. It separates runs completely,
  but needs a directory under the log: creation, deletion and a directory
  sync per open, and recovery across several files. The `Storage` trait is
  one byte space with five calls, and the simulator models one file; a file
  per run would double both.
- *A log number in every record*, as RocksDB's recyclable record format
  does. It also separates runs, but costs 4 to 8 bytes on every record
  instead of 25 bytes per open. A replay log sees far more records than
  opens, so the marker is cheaper, and it leaves a visible boundary between
  runs.

**Frontier slots (D2 C).** The durable frontier, the length that the last
successful flush covered, lives in two 16-byte slots after the header. A
flush syncs the data, writes the slot that holds the older sequence, and
syncs again, so a slot never names data that is not durable. Recovery reads
both and takes the valid slot with the newer sequence. Sequences compare in
serial-number arithmetic, so the order survives the wrap after `u32::MAX`
(`codec::tests::slot_newer_than_wraps`). A torn or damaged slot leaves the
other one, which costs at most one flush of frontier progress and never data
(`log::tests::a_torn_newer_slot_falls_back_to_the_other`). A frontier field
inside the header was rejected: rewriting the header on every flush would
let one torn write make the whole log unreadable.

## 4. Invariants

`A` is the list of payloads appended since the last open; `s` is the number
of records that the last successful flush or open covered. After any
modelled crash, `open` succeeds and returns `R`.

| # | Name | Statement | Checked by |
|---|---|---|---|
| I1 | Prefix | `R` is a prefix of `A`. | state machine: `tests/properties.rs`, fuzz target `ops` |
| I2 | Durability | `R` holds at least `s` records. | state machine |
| I3 | Idempotence | Closing and opening again cuts nothing and returns `R`. | state machine, on a fork of the disk; fuzz target `recover` |
| I4 | Continuity | Appends continue at index `len(R)`. I1 to I3 hold across any number of crash cycles, with `A` reset to `R` after each. | state machine |
| I5 | Read-back | Without a crash, iteration from the base index returns exactly `A`. | state machine, after every step without an armed fuse |
| I6 | Total decoder | For arbitrary bytes, decoding and `open` never panic and never allocate a data payload past the cap or a marker payload past its fixed 8 bytes. A frame is accepted only if kind, length, index and chained CRC verify, and it re-encodes to the same bytes. | `codec::tests::i6_*`; fuzz targets `decode` and `recover` |
| I7 | Poison | After an injected I/O error every call fails, and a reopen still satisfies I1 and I2. | state machine; `log::tests::an_io_error_poisons_the_log`, `log::tests::a_read_error_poisons_the_log`, `log::tests::failed_flush_keeps_the_watermark_and_poisons` |

The state machine (`tests/machine/mod.rs`) starts from empty storage, runs
opens, appends, flushes, clean reopens, crashes and armed fuses, and checks
the invariants after every step. `tests/properties.rs` and the fuzz target
`ops` generate those operations; most payloads come from four fixed ones,
so identical and equal-length rewrites are common. `tests/properties.rs`
keeps the seeds of failures in `proptest-regressions/properties.txt`.

## 5. Decisions D1 to D3, in Afri's words

| # | Decision | Answer | Reason |
|---|---|---|---|
| D1 | Sync policy | C. Background flush with a durable watermark | "Closest to the async persistence of the role model." |
| D2 | Recovery policy at the first fault | C. Durable frontier | "Separates rot from tail." |
| D3 | Growth and pruning | A. One file, no pruning | "Growth is a documented limit. Within budget." |

What the answers changed:

- **D1 C** needed a thread, which the first plan ruled out. Afri kept C and
  amended the plan. The log stays single-threaded, and `flush` is one step
  of the flusher; one optional thread in `src/flusher.rs` owns the log
  behind one `Mutex` and runs that step on a timer. The state machine calls
  `flush` itself, so every test stays deterministic, and four directed tests
  cover the flusher (`flusher::tests`). The budget of library code rose
  from 600 to 900 lines.
- **D2 C** added the two frontier slots to the format (section 3), and the
  errors `OpenError::Frontier` and `OpenError::Corrupt`.
- **D3 A** keeps one file; growth is a limit (section 7).

## 6. What the tests found

### Real findings

#### Finding 1: a header left by a failed creation was lost behind a marker

- **Found by:** the state machine (`tests/properties.rs`), in the first
  100,000-case run of M3, after 93,570 passing cases. The seed is in
  `proptest-regressions/properties.txt`.
- **Minimal counterexample:**
  `ArmFuse(2, Error); Reopen; ArmFuse(2, Crash { outcomes: [Tear(0), Apply], gap: Random(0) }); Open; Reopen`.
- **What happened:** the sync of a creation failed, so the header could be
  read but was not durable. The next open read it, found it valid, and
  wrote the first open marker at offset 56. The crash kept the marker and
  dropped the header, which left 81 bytes behind an invalid header. Storage
  longer than a header with an invalid header is a hard error, so no open
  succeeded again: "open succeeds after any modelled crash" was broken.
- **Root cause:** implementation. `open` treated a header it could read as
  durable. The creation rule of the handoff (write the header, sync, then
  continue) covers the open that creates the log, not a later open after
  that creation's sync failed.
- **Fix:** an open that finds an existing header syncs before it writes
  past it.
- **Regression test:**
  `log::tests::open_syncs_a_header_left_by_a_failed_creation`, which crashes
  the second open at every step in turn. Without the fix it fails at step 2
  with "cannot open the log: invalid log header".

### Seeded bugs

Each bug of handoff section 8.2 is kept as a patch in `seeded-bugs/`.
`git apply` seeds it, `git apply -R` reverts it. Under D1 C, bugs 4 and 6
read "flush" for "sync". The catching command of bugs 2 to 6 is
`PROPTEST_DISABLE_FAILURE_PERSISTENCE=1 PROPTEST_CASES=100000 cargo test
--all-features --test properties`; the switch keeps the bug's seed out of
`proptest-regressions/`. The case counts are those of the recorded run,
since every run draws new cases. The catching command of bug 1 is
`cargo test --all-features --lib a_stale_frame_with_a_matching_index_is_rejected`.

| # | Bug | Caught by | Failing case | Failure |
|---|---|---|---|---|
| 1 | CRC not chained | directed test `log::tests::a_stale_frame_with_a_matching_index_is_rejected` | (built by hand) | I1: `R = [xxxxxxxx, old]`, the stale `old` came back |
| 2 | No open marker | property run | 13,886 | I1: `R [ab, ""] is not a prefix of A [ab, a, ""]` |
| 3 | Recovery leaves the faulty tail in place | property run | 1 | the next open fails (I3): "synced frame at offset 81 changed" |
| 4 | Flush does not reach storage | property run | 1 | I2: `R holds 0 records, the last flush covered 1` |
| 5 | Header and first marker under one sync | property run | 135 | open after a crash during creation fails: "invalid log header" |
| 6 | No poison after a failed flush | property run | 4 | I7: `read returned Ok(Some([]))` |

Minimal counterexamples, as proptest shrank them:

- **Bug 2:** `ArmFuse(5, Crash { outcomes: [Drop, Apply], gap: Random(0) });
  Open; Append(ab); Append(""); Open; Append(ab); Flush; Append(a);
  Append(""); Crash { outcomes: [Drop, Apply], gap: Stale }; Open`. Without
  a marker the second run rewrites `ab` at the same offset with the same
  CRC; the crash drops `a` and the gap under the persisted `""` holds the
  first run's `""` frame, which verifies after the identical `ab`.
- **Bug 3:** `Open; Append([]); Crash { outcomes: [Tear(4693)], gap:
  Random(0) }; Reopen`. The handoff expects a lost synced record (I2).
  Under D2 C the failure surfaces one step earlier: the flush after the left
  tail moves the frontier past it, so the next open finds a fault below the
  frontier and refuses to start.
- **Bug 4:** `Open; Append([]); Flush; Crash { outcomes: [], gap: Random(0)
  }; Open`.
- **Bug 5:** `ArmFuse(2, Crash { outcomes: [Tear(0), Apply], gap: Random(0)
  }); Reopen; Open`. The crash tears the header and keeps the marker.
- **Bug 6:** `Open; ArmFuse(1, Error); Append([]); Flush`. The log answers
  reads after the failed flush.

**The generator was too weak for bug 2 at first.** The first payload
generator drew 0 to 8 bytes over two symbols, so two payloads were
identical only about one time in forty, and 100,000 cases missed bug 2.
Handoff section 8.1 asks for identical rewrites to be common, so the
generator now draws most payloads from four fixed ones (empty, `a`, `b`,
`ab`), and the run above caught bug 2.

**Random search missed bug 1.** Two 100,000-case runs (before and after
the stronger generator) and 10 minutes of the `ops` fuzz target passed
with the CRC unchained. The open marker shifts every frame of a new run by
25 bytes, so a stale frame left by an earlier run lands at a different
offset than the record of the same index, and the index check rejects it;
the chained CRC is never the only defence. It becomes the only defence
when an earlier record is exactly 25 bytes longer than its rewrite, which
cancels the shift: that needs a payload of at least 25 bytes, a tear of
that record with its successor kept, a rewrite 25 bytes shorter, and a
stale outcome on the successor's rewrite. The directed test builds exactly
that case; with the CRC chained it passes, with bug 1 it fails.

## 7. Non-goals and known limits

Non-goals: concurrent writers and multi-process locking; authentication,
encryption and compression; repair of damaged synced bytes; performance
claims; platforms other than Linux.

Known limits:

- **Unbounded growth (D3 A).** One file, never pruned: the log grows until
  the disk is full. Only recovery shortens it, at a fault above the
  frontier: the one `truncate` call of `src/log.rs` sits in `open`
  (`grep -n truncate src/log.rs`).
- **One marker frame per start.** Every open appends 25 bytes
  (`log::tests::every_open_appends_a_synced_marker`).
- **Offset table in memory.** One entry per record, its offset and the CRC
  it chains to, 16 bytes with padding
  (`log::tests::an_offset_table_entry_takes_16_bytes`), plus the spare
  capacity of the `Vec` that holds them: a log of a billion records needs
  at least 16 GB of memory to open.
- **Failed syncs.** The simulator lets a later sync persist what a failed
  one left pending (section 2,
  `sim::tests::failed_sync_leaves_writes_pending`). Against a kernel that
  drops dirty pages after a failed fsync, a process that reopens the log in
  the same boot can read records the disk never got; a reboot clears that
  state.
- **Rot is detected, not repaired.** A changed byte in a frame below the
  frontier fails `open` with that frame's offset
  (`log::tests::a_changed_synced_byte_fails_open`). A damaged slot falls
  back to the other one
  (`log::tests::a_torn_newer_slot_falls_back_to_the_other`); with both
  slots damaged no frontier is left, and `open` cuts at the damaged frame
  as D2 A would (`log::tests::losing_both_slots_cuts_a_damaged_synced_frame`).
  A frame that changes after open fails its read with `Error::Corrupt` and
  leaves the log usable (`log::tests::a_changed_frame_fails_read`).
- **Index space.** `append` refuses a record whose successor index would not
  fit in a `u64`, so the next marker always has an index
  (`log::tests::index_space_runs_out`).
- **Simulator.** Stale bytes reach one write back: what the range held just
  before the write was issued, nothing older (`sim::tests::outcome_stale`,
  `sim::tests::stale_bytes_include_an_earlier_pending_write`,
  `sim::tests::stale_bytes_reach_one_write_back`). The
  simulated disk holds at most 1 GiB (`grep -n 'const MAX_DISK'
  src/sim.rs`); a span past it fails instead of exhausting memory
  (`sim::tests::span_beyond_the_disk_fails`).
- **Fuzz depth.** How far the fuzzers get past the CRC checks is not
  measured; `cargo +nightly fuzz coverage decode` needs the nightly
  `llvm-tools` component and fails without it.

## 8. Next steps

1. Range sync over the same frame codec: a follower asks
   `GetRange { from, max }` and gets at most `max` frames. Property: under
   arbitrary splits, duplicates and disconnects, the follower's log is a
   prefix of the leader's durable log. Fuzz the wire decoder.
2. `cargo mutants` over the library: no missed mutant without a written
   reason.
3. A `kill -9` smoke test against `FileStorage`.
4. Measure fuzz depth with `cargo fuzz coverage`.
5. Pruning, D3 B or C, once growth matters.
