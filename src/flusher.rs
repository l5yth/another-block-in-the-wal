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

//! The background flusher: one thread that flushes a log on a timer.
//!
//! This is the only place with a thread or a lock. The log itself stays
//! single-threaded; the flusher owns it behind one `Mutex`, and every call on
//! the log, the thread's flushes included, takes that lock.

use crate::{Error, Log, Storage};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// A log whose pending records a background thread flushes on a timer, so
/// [`Log::durable_len`] advances without a call to [`Log::flush`].
#[derive(Debug)]
pub struct Flusher<S: Storage> {
    /// The log and the stop flag, shared with the thread.
    shared: Arc<Shared<S>>,
    /// The thread, until it is joined.
    thread: Option<JoinHandle<()>>,
}

/// What the flusher and its thread share.
#[derive(Debug)]
struct Shared<S: Storage> {
    /// The log.
    log: Mutex<Log<S>>,
    /// Set when the thread should stop.
    stop: AtomicBool,
}

impl<S: Storage + Send + 'static> Flusher<S> {
    /// Moves `log` behind a lock and starts a thread that flushes it every
    /// `interval`. A failed flush poisons the log, as a failed
    /// [`Log::flush`] does: `append`, `flush` and `read` then fail on it with
    /// [`Error::Poisoned`], and `iter_from` yields only that error.
    ///
    /// # Errors
    ///
    /// The I/O error of spawning the thread.
    pub fn spawn(log: Log<S>, interval: Duration) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            log: Mutex::new(log),
            stop: AtomicBool::new(false),
        });
        let worker = Arc::clone(&shared);
        let run = move || worker.run(interval);
        let builder = thread::Builder::new().name("log-flusher".into());
        let thread = builder.spawn(run)?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    /// Locks the log for a call or a few; the thread waits meanwhile.
    ///
    /// # Errors
    ///
    /// [`Error::Poisoned`] when a thread panicked while it held the lock.
    pub fn lock(&self) -> Result<MutexGuard<'_, Log<S>>, Error> {
        self.shared.log.lock().or(Err(Error::Poisoned))
    }
}

impl<S: Storage> Shared<S> {
    /// The thread: flush, sleep up to `interval`, until told to stop.
    fn run(&self, interval: Duration) {
        while !self.stop.load(Ordering::Acquire) {
            thread::park_timeout(interval);
            // A failed flush poisons the log, and a poisoned lock means a
            // caller panicked; either way callers see it on their next call.
            let _ = self.log.lock().map(|mut log| log.flush());
        }
    }
}

impl<S: Storage> Drop for Flusher<S> {
    /// Stops the thread after its current or next flush, and joins it.
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        // The thread is only ever taken here, so this always finds it.
        let _ = self.thread.take().map(|thread| {
            thread.thread().unpark();
            thread.join()
        });
    }
}

#[cfg(test)]
mod tests;
