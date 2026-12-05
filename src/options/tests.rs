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

//! Unit tests for [`Options`](super::Options).

use super::{DEFAULT_MAX_PAYLOAD, Options};

/// The defaults are the values SPEC K9 fixes: base index 0, cap 16 MiB.
#[test]
fn defaults_match_spec() {
    let options = Options::default();
    assert_eq!(options.base_index, 0);
    assert_eq!(options.max_payload, 16_777_216);
    assert_eq!(DEFAULT_MAX_PAYLOAD, 16_777_216);
}
