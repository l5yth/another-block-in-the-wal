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

//! Unit tests for [`FileStorage`](super::FileStorage) on a real file system.

use super::{FileStorage, Storage};
use std::path::{Path, PathBuf};
use std::{env, fs, io, process};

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

/// Reads `len` bytes at `offset`.
fn read(storage: &impl Storage, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![0; len];
    storage.read_at(offset, &mut buf)?;
    Ok(buf)
}

/// Every call of the trait on a new file, then a reopen of the same path.
#[test]
fn file_storage_round_trip() {
    let dir = TempDir::new("round-trip");
    let path = dir.path().join("log");
    let mut storage = FileStorage::open(&path).unwrap();
    assert_eq!(storage.len().unwrap(), 0);

    storage.write_at(0, b"hello").unwrap();
    storage.write_at(5, b" world").unwrap();
    storage.sync().unwrap();
    assert_eq!(storage.len().unwrap(), 11);
    assert_eq!(read(&storage, 0, 11).unwrap(), b"hello world");

    storage.truncate(5).unwrap();
    storage.sync().unwrap();
    assert_eq!(storage.len().unwrap(), 5);
    let past_end = read(&storage, 3, 4).unwrap_err();
    assert_eq!(past_end.kind(), io::ErrorKind::UnexpectedEof);
    drop(storage);

    let storage = FileStorage::open(&path).unwrap();
    assert_eq!(storage.len().unwrap(), 5);
    assert_eq!(read(&storage, 0, 5).unwrap(), b"hello");
}

/// A file in a directory that does not exist cannot be created.
#[test]
fn file_storage_open_in_missing_directory_fails() {
    let dir = TempDir::new("missing-parent");
    let error = FileStorage::open(&dir.path().join("absent").join("log")).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
}
