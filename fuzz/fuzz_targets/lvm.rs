// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.
//! Arbitrary bytes as a physical volume (label, area header, text): probe, assemble and read
//! every volume at both ends.
#![no_main]

use std::sync::Arc;

use atlas_fs_core::io::block::{BlockSource, MemSource};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let source: Arc<dyn BlockSource> = Arc::new(MemSource::new(data.to_vec()));
    let Ok(Some(member)) = atlas_lvm::probe(&*source) else {
        return;
    };
    if let Ok(group) = atlas_lvm::assemble(&[(member, source)]) {
        let mut buf = vec![0u8; 512];
        for volume in group.volumes {
            if let Some(source) = volume.source {
                let _ = source.read_at(0, &mut buf);
                let _ = source.read_at(source.len().saturating_sub(512), &mut buf);
            }
        }
    }
});
