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

//! The directed tests of the flusher thread (SPEC D1 C, ACCEPTANCE C7): it
//! flushes on its own, a failed flush poisons the log, dropping the flusher
//! stops and joins the thread, and a poisoned lock is reported.

#![allow(clippy::arithmetic_side_effects)]

use super::Flusher;
use crate::{Error, Log, Options, Storage};
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{io, thread};

/// Bytes in memory that threads can share, with a switch that makes every
/// sync fail.
#[derive(Clone, Debug, Default)]
struct MemStorage {
    /// The bytes.
    bytes: Arc<Mutex<Vec<u8>>>,
    /// While set, every sync fails.
    fail_sync: Arc<AtomicBool>,
}

impl Storage for MemStorage {
    fn len(&self) -> io::Result<u64> {
        Ok(self.bytes.lock().unwrap().len() as u64)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let bytes = self.bytes.lock().unwrap();
        let start = offset as usize;
        let found = bytes
            .get(start..start + buf.len())
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        buf.copy_from_slice(found);
        Ok(())
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        let mut bytes = self.bytes.lock().unwrap();
        let (start, end) = (offset as usize, offset as usize + data.len());
        if bytes.len() < end {
            bytes.resize(end, 0);
        }
        bytes[start..end].copy_from_slice(data);
        Ok(())
    }

    fn truncate(&mut self, len: u64) -> io::Result<()> {
        self.bytes.lock().unwrap().resize(len as usize, 0);
        Ok(())
    }

    fn sync(&mut self) -> io::Result<()> {
        if self.fail_sync.load(Ordering::SeqCst) {
            return Err(io::Error::other("sync failed"));
        }
        Ok(())
    }
}

/// A flusher with a 1 ms timer over a new log on `storage`.
fn spawn(storage: &MemStorage) -> Flusher<MemStorage> {
    let (log, _) = Log::open(storage.clone(), Options::default()).unwrap();
    Flusher::spawn(log, Duration::from_millis(1)).unwrap()
}

/// Whether `done` holds within five seconds.
fn eventually(mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        thread::sleep(Duration::from_millis(1));
    }
    done()
}

/// The thread makes an appended record durable without a manual flush.
#[test]
fn flusher_advances_the_watermark() {
    let storage = MemStorage::default();
    let flusher = spawn(&storage);
    let index = flusher.lock().unwrap().append(b"block").unwrap();
    assert_eq!(index, 0);
    assert!(eventually(|| flusher.lock().unwrap().durable_len() == 1));
}

/// A sync that fails inside the thread poisons the log: `append`, `flush`
/// and `read` then fail on it, and `iter_from` yields only errors.
#[test]
fn failed_flush_poisons_the_log() {
    let storage = MemStorage::default();
    let flusher = spawn(&storage);
    storage.fail_sync.store(true, Ordering::SeqCst);
    flusher.lock().unwrap().append(b"block").unwrap();
    assert!(eventually(|| matches!(
        flusher.lock().unwrap().read(0),
        Err(Error::Poisoned)
    )));
    let append = flusher.lock().unwrap().append(b"more");
    assert!(matches!(append, Err(Error::Poisoned)));
    let flush = flusher.lock().unwrap().flush();
    assert!(matches!(flush, Err(Error::Poisoned)));
    let items: Vec<_> = flusher.lock().unwrap().iter_from(0).collect();
    assert!(matches!(items.as_slice(), [Err(Error::Poisoned)]));
    assert_eq!(flusher.lock().unwrap().durable_len(), 0);
}

/// Dropping the flusher stops and joins the thread, which drops the log and
/// its storage.
#[test]
fn drop_stops_the_thread() {
    let storage = MemStorage::default();
    let flusher = spawn(&storage);
    assert!(Arc::strong_count(&storage.bytes) > 1);
    drop(flusher);
    assert_eq!(Arc::strong_count(&storage.bytes), 1);
}

/// A panic while the lock is held poisons the lock, and the flusher reports
/// it instead of panicking in turn.
#[test]
fn lock_reports_a_poisoned_lock() {
    let storage = MemStorage::default();
    let flusher = spawn(&storage);
    let panicked = panic::catch_unwind(AssertUnwindSafe(|| {
        let _log = flusher.lock().unwrap();
        panic!("a caller panics while holding the log");
    }));
    assert!(panicked.is_err());
    assert!(matches!(flusher.lock(), Err(Error::Poisoned)));
}
