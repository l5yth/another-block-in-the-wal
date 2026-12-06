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

//! Limits a log is opened with.

/// Default cap on the payload of one frame: 16 MiB.
pub const DEFAULT_MAX_PAYLOAD: u32 = 16 * 1024 * 1024;

/// Settings for opening a log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    /// Index of the first data record when the log is created. An existing
    /// log keeps the base index stored in its header.
    pub base_index: u64,
    /// Largest payload a data record may carry, in bytes. A data frame that
    /// claims more is rejected before anything is allocated for it; an open
    /// marker is checked against its fixed 8 bytes instead.
    pub max_payload: u32,
}

impl Default for Options {
    /// Base index 0 and a payload cap of [`DEFAULT_MAX_PAYLOAD`].
    fn default() -> Self {
        Self {
            base_index: 0,
            max_payload: DEFAULT_MAX_PAYLOAD,
        }
    }
}

#[cfg(test)]
mod tests;
