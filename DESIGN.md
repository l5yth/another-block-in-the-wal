<!--
SPDX-FileCopyrightText: 2026-2027 Afri Blanck (@l5yth)
SPDX-License-Identifier: Apache-2.0
-->

# Design of another-block-in-the-wal

Sections 1 to 4, 7 and 8 are written at milestone M6. Sections 5 and 6 grow
as decisions are made and the tests find things.

## 1. Problem and role model

Written at M6.

## 2. Crash model

Written at M6.

## 3. Format

Written at M6.

## 4. Invariants

Written at M6.

## 5. Decisions D1 to D3, in Afri's words

| # | Decision | Answer | Reason |
|---|---|---|---|
| D1 | Sync policy | C. Background flush with a durable watermark | "Closest to the async persistence of the role model." |
| D2 | Recovery policy at the first fault | C. Durable frontier | "Separates rot from tail." |
| D3 | Growth and pruning | open | |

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
`PROPTEST_CASES=100000 cargo test --all-features --test properties`; the
case counts are those of the recorded run, since every run draws new cases.

| # | Bug | Caught by | Failing case | Failure |
|---|---|---|---|---|
| 1 | CRC not chained | directed test `log::tests::a_stale_frame_with_a_matching_index_is_rejected` | (built by hand) | I1: `R = [xxxxxxxx, old]`, the stale `old` came back |
| 2 | No open marker | property run | 13,886 | I1: `R [ab, ""] is not a prefix of A [ab, a, ""]` |
| 3 | Recovery leaves the faulty tail in place | property run | 1 | open after a modelled crash fails: "synced frame at offset 81 changed" |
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

Written at M6.

## 8. Next steps

Written at M6.
