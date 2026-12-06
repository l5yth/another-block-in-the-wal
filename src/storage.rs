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

//! Where the bytes of a log live: the [`Storage`] trait and [`FileStorage`].

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;

/// Byte storage under a log: a file in production, a simulator in tests.
///
/// Every byte the log reads or writes passes through these five calls, and
/// the log keeps no buffer of its own. A write or truncation is durable once
/// a later [`Storage::sync`] returns `Ok`, and not before.
#[expect(
    clippy::len_without_is_empty,
    reason = "emptiness is `len()? == 0`; a sixth call would be one more path for every storage"
)]
pub trait Storage {
    /// Length of the stored bytes.
    ///
    /// # Errors
    ///
    /// Any I/O error of the storage.
    fn len(&self) -> io::Result<u64>;

    /// Fills `buf` with the bytes at `offset`.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::UnexpectedEof`] when the range ends past the stored
    /// bytes, and any I/O error of the storage.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;

    /// Writes `data` at `offset`, growing the storage when it ends there or
    /// earlier.
    ///
    /// # Errors
    ///
    /// Any I/O error of the storage.
    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()>;

    /// Cuts or extends the storage to `len` bytes.
    ///
    /// # Errors
    ///
    /// Any I/O error of the storage.
    fn truncate(&mut self, len: u64) -> io::Result<()>;

    /// Makes every earlier write and truncation durable.
    ///
    /// # Errors
    ///
    /// Any I/O error of the storage. After an error nothing is known about
    /// what became durable, and a retry proves nothing.
    fn sync(&mut self) -> io::Result<()>;
}

/// [`Storage`] on a file: positional reads and writes through `std::fs`, no
/// buffering, and `sync_data` for [`Storage::sync`]. Linux is the tested
/// platform.
#[derive(Debug)]
pub struct FileStorage {
    /// The open file.
    file: File,
}

impl FileStorage {
    /// Opens the file at `path` for reading and writing, and creates it when
    /// it does not exist. A creation syncs the parent directory, so the new
    /// file survives a crash.
    ///
    /// # Errors
    ///
    /// Any I/O error of opening or creating the file, or of syncing its
    /// directory.
    pub fn open(path: &Path) -> io::Result<Self> {
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        let file = match options.clone().create_new(true).open(path) {
            Ok(file) => {
                let parent = path.parent().filter(|dir| !dir.as_os_str().is_empty());
                File::open(parent.unwrap_or(Path::new(".")))?.sync_all()?;
                file
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => options.open(path)?,
            Err(error) => return Err(error),
        };
        Ok(Self { file })
    }
}

impl Storage for FileStorage {
    fn len(&self) -> io::Result<u64> {
        Ok(self.file.metadata()?.len())
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.file.read_exact_at(buf, offset)
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.file.write_all_at(data, offset)
    }

    fn truncate(&mut self, len: u64) -> io::Result<()> {
        self.file.set_len(len)
    }

    fn sync(&mut self) -> io::Result<()> {
        self.file.sync_data()
    }
}

#[cfg(test)]
mod tests;
