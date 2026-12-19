// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Hand-built physical volumes for tests and for callers that test their own grouping
//! (feature `test-util`). The groups `lvm` makes are checked in `tests/lvm.rs`.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::indexing_slicing
)]

use crate::crc::crc;

/// The group identifier every built PV carries (with dashes, as in the text).
pub const VG_ID: &str = "AAAAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAAAA";

/// A PV image: label at sector 1, one metadata area at 4 KiB holding `text`, data from 1 MiB.
/// `seqno` goes into the text; the data area is filled with `fill`.
pub fn pv(pv_id: &str, text: &str, size: usize, fill: u8) -> Vec<u8> {
    let mut disk = vec![fill; size];
    disk[..1 << 20].fill(0);
    let mut label = vec![0u8; 512];
    label[..8].copy_from_slice(b"LABELONE");
    label[8..16].copy_from_slice(&1u64.to_le_bytes());
    label[20..24].copy_from_slice(&32u32.to_le_bytes());
    label[24..32].copy_from_slice(b"LVM2 001");
    let header = &mut label[32..];
    header[..32].copy_from_slice(pv_id.as_bytes());
    header[32..40].copy_from_slice(&(size as u64).to_le_bytes());
    header[40..48].copy_from_slice(&(1u64 << 20).to_le_bytes());
    // second data-area entry and the terminators are zero
    header[72..80].copy_from_slice(&4096u64.to_le_bytes());
    header[80..88].copy_from_slice(&((1u64 << 20) - 4096).to_le_bytes());
    let sum = crc(&label[20..]);
    label[16..20].copy_from_slice(&sum.to_le_bytes());
    disk[512..1024].copy_from_slice(&label);

    let area = 4096usize;
    let size_area = (1usize << 20) - 4096;
    let mut text_bytes = text.as_bytes().to_vec();
    text_bytes.push(0);
    let mut header = vec![0u8; 512];
    header[4..20].copy_from_slice(b" LVM2 x[5A%r0N*>");
    header[20..24].copy_from_slice(&1u32.to_le_bytes());
    header[24..32].copy_from_slice(&(area as u64).to_le_bytes());
    header[32..40].copy_from_slice(&(size_area as u64).to_le_bytes());
    header[40..48].copy_from_slice(&512u64.to_le_bytes());
    header[48..56].copy_from_slice(&(text_bytes.len() as u64).to_le_bytes());
    header[56..60].copy_from_slice(&crc(&text_bytes).to_le_bytes());
    let sum = crc(&header[4..]);
    header[..4].copy_from_slice(&sum.to_le_bytes());
    disk[area..area + 512].copy_from_slice(&header);
    disk[area + 512..area + 512 + text_bytes.len()].copy_from_slice(&text_bytes);
    disk
}

/// A PV image that keeps no metadata copy, as `pvcreate --pvmetadatacopies 0` leaves one: the
/// header lists no metadata area.
pub fn bare_pv(pv_id: &str, size: usize, fill: u8) -> Vec<u8> {
    let mut disk = pv(pv_id, "", size, fill);
    // The header's second entry list holds the one area; the label's checksum follows.
    disk[512 + 32 + 72..512 + 32 + 88].fill(0);
    let sum = crc(&disk[512 + 20..1024]);
    disk[512 + 16..512 + 20].copy_from_slice(&sum.to_le_bytes());
    disk[4096..4608].fill(0);
    disk
}

/// The metadata text of a group `vg` of two PVs (`pv0`, `pv1`, 14 extents of 1 MiB each, data at
/// 1 MiB) with one linear volume `data` of `extents` extents starting on `pv0`.
pub fn text(seqno: u64, pv_ids: [&str; 2], extents: u64, second_extent: u64) -> String {
    format!(
        r#"vg {{
id = "{VG_ID}"
seqno = {seqno}
extent_size = 2048
physical_volumes {{
pv0 {{
id = "{}"
pe_start = 2048
pe_count = 14
}}
pv1 {{
id = "{}"
pe_start = 2048
pe_count = 14
}}
}}
logical_volumes {{
data {{
id = "BBBBBB-BBBB-BBBB-BBBB-BBBB-BBBB-BBBBBB"
status = ["READ", "WRITE", "VISIBLE"]
segment_count = 2
segment1 {{
start_extent = 0
extent_count = {extents}
type = "striped"
stripe_count = 1
stripes = ["pv0", 0]
}}
segment2 {{
start_extent = {extents}
extent_count = {second_extent}
type = "striped"
stripe_count = 1
stripes = ["pv1", 0]
}}
}}
}}
}}
contents = "Text Format Volume Group"
version = 1
"#,
        pv_ids[0], pv_ids[1]
    )
}
