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

Recorded at M4.

## 7. Non-goals and known limits

Written at M6.

## 8. Next steps

Written at M6.
