// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.
//! Arbitrary metadata text over two sound physical volumes: assemble for writing, write through
//! every volume that is given a target, and check that no label or metadata byte moved and that a
//! read gives back what was written.
#![no_main]

use std::sync::Arc;

use atlas_fs_core::io::block::{BlockTarget, MemTarget};
use atlas_lvm::testing::pv;
use libfuzzer_sys::fuzz_target;

const IDS: [&str; 2] = [
    "PVAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    "PVBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB",
];
const SIZE: usize = 4 << 20;
/// Where the data area starts: the label and the metadata area lie before it.
const DATA: usize = 1 << 20;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    if text.len() > 64 * 1024 {
        return;
    }
    let disks: Vec<Arc<MemTarget>> = IDS
        .iter()
        .map(|id| Arc::new(MemTarget::new(pv(id, text, SIZE, 0))))
        .collect();
    let mut members = Vec::new();
    for disk in &disks {
        let target: Arc<dyn BlockTarget> = disk.clone();
        let Ok(Some(member)) = atlas_lvm::probe(&*target) else {
            return;
        };
        members.push((member, target));
    }
    let heads: Vec<Vec<u8>> = disks.iter().map(|d| d.snapshot()[..DATA].to_vec()).collect();
    let Ok(group) = atlas_lvm::assemble_writable(&members) else {
        return;
    };
    for volume in group.volumes.iter().take(64) {
        let Some(target) = &volume.target else {
            continue;
        };
        assert!(volume.read_only.is_none());
        let len = target.len();
        for at in [0, len / 2, len.saturating_sub(4096), len / 3] {
            let size = usize::try_from(len.saturating_sub(at).min(4096)).unwrap();
            let bytes = vec![0x5Au8; size];
            if size == 0 || target.write_at(at, &bytes).is_err() {
                continue;
            }
            let mut back = vec![0u8; size];
            target.read_at(at, &mut back).expect("written, so readable");
            assert!(back == bytes, "a write is not what reads back");
        }
        // Across a megabyte: segment and stripe joins.
        if len > 2 << 20 {
            let _ = target.write_at((1 << 20) - 1000, &vec![0xC3u8; 200 * 1024]);
        }
        let _ = target.flush();
    }
    for (disk, head) in disks.iter().zip(&heads) {
        assert!(disk.snapshot()[..DATA] == head[..], "metadata was written");
    }
});
