// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! The checksum of labels, metadata area headers and metadata text: CRC-32 (the reflected
//! 0xEDB88320 polynomial) seeded with 0xF597A6CF and not inverted at the end. Checked against
//! labels and areas written by `lvm` 2.03.

const SEED: u32 = 0xF597_A6CF;

const fn table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        #[allow(clippy::cast_possible_truncation, clippy::arithmetic_side_effects)]
        let mut c = i as u32;
        let mut bit = 0;
        while bit < 8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0xEDB8_8320
            } else {
                c >> 1
            };
            #[allow(clippy::arithmetic_side_effects)]
            {
                bit += 1;
            }
        }
        #[allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
        {
            table[i] = c;
            i += 1;
        }
    }
    table
}

static TABLE: [u32; 256] = table();

/// The checksum of `data`.
pub(crate) fn crc(data: &[u8]) -> u32 {
    crc_continue(SEED, data)
}

/// The checksum of more data after `crc` of the data before it.
pub(crate) fn crc_continue(mut state: u32, data: &[u8]) -> u32 {
    for &byte in data {
        let index = usize::from((state ^ u32::from(byte)).to_le_bytes()[0]);
        state = TABLE.get(index).copied().unwrap_or(0) ^ (state >> 8);
    }
    state
}
