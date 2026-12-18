// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.
//! Hand-built groups whose metadata lies about the disks: nothing panics, nothing reads outside.

use std::sync::Arc;

use atlas_fs_core::io::block::{BlockSource, MemSource};
use atlas_lvm::testing::{pv, text};
use atlas_lvm::{State, VolumeGroup, assemble, probe};

const A: &str = "PVAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const B: &str = "PVBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
const MIB: usize = 1 << 20;

fn group(text: &str, size: usize, both: bool) -> VolumeGroup {
    try_group(text, size, both).expect("assembled")
}

fn try_group(text: &str, size: usize, both: bool) -> Option<VolumeGroup> {
    let mut members = Vec::new();
    for (id, fill) in [(A, 0xA1u8), (B, 0xB2)] {
        if id == B && !both {
            continue;
        }
        let source: Arc<dyn BlockSource> = Arc::new(MemSource::new(pv(id, text, size, fill)));
        members.push((probe(&*source).unwrap().expect("a PV"), source));
    }
    assemble(&members).ok()
}

#[test]
fn a_hand_built_group_maps_each_extent_to_its_disk() {
    let vg = group(&text(7, [A, B], 14, 2), 16 * MIB, true);
    assert_eq!(
        (vg.state, vg.seqno, vg.volumes.len()),
        (State::Complete, 7, 1)
    );
    let source = vg.volumes[0].source.as_ref().unwrap();
    assert_eq!(source.len(), 16 * MIB as u64);
    let mut buf = [0u8; 512];
    // Across the join of the two disks: 256 bytes of each.
    source.read_at(14 * MIB as u64 - 256, &mut buf).unwrap();
    assert!(buf[..256].iter().all(|b| *b == 0xA1) && buf[256..].iter().all(|b| *b == 0xB2));
    assert!(source.read_at(16 * MIB as u64 - 256, &mut buf).is_err());
}

#[test]
fn extents_that_reach_past_the_disk_or_the_group_are_not_offered() {
    // The metadata says 14 extents; the disk is only 8 MiB.
    let vg = group(&text(1, [A, B], 14, 2), 8 * MIB, true);
    assert!(vg.volumes[0].source.is_none());
    // More extents on a PV than the PV has.
    let vg = group(&text(1, [A, B], 15, 1), 16 * MIB, true);
    assert!(vg.volumes[0].source.is_none());
}

#[test]
fn a_missing_disk_makes_the_volume_unavailable_and_the_group_degraded() {
    let vg = group(&text(1, [A, B], 14, 2), 16 * MIB, false);
    assert_eq!(
        (vg.state, vg.present, vg.missing.len()),
        (State::Degraded, 1, 1)
    );
    assert!(vg.volumes[0].source.is_none());
}

#[test]
fn nonsense_metadata_is_unreadable_not_a_panic() {
    let base = text(1, [A, B], 14, 2);
    for broken in [
        base.replace("extent_size = 2048", "extent_size = 0"),
        base.replace("extent_size = 2048", "extent_size = 99999999999999999"),
        base.replace("start_extent = 14", "start_extent = 3"),
        base.replace("stripe_count = 1", "stripe_count = 0"),
        base.replace("extent_count = 14", "extent_count = 0"),
        base.replace("seqno = 1", "seqno = -5"),
        base.replace("pe_start = 2048", "pe_start = 18446744073709551615"),
    ] {
        // A PV whose own text does not parse is a member of no group: nothing to assemble.
        let Some(vg) = try_group(&broken, 16 * MIB, true) else {
            continue;
        };
        let readable = vg.volumes.iter().filter(|v| v.source.is_some()).count();
        assert!(vg.state == State::Unreadable || readable == 0, "{broken}");
    }
}

#[test]
fn a_label_or_area_header_that_does_not_check_out_is_not_a_member() {
    let mut bytes = pv(A, &text(1, [A, B], 14, 2), 16 * MIB, 0);
    bytes[600] ^= 1; // inside the label's checksummed part
    assert!(probe(&MemSource::new(bytes)).unwrap().is_none());
    let mut bytes = pv(A, &text(1, [A, B], 14, 2), 16 * MIB, 0);
    bytes[4096 + 100] ^= 1; // the area header
    let member = probe(&MemSource::new(bytes)).unwrap().unwrap();
    assert!(member.damage.is_some() && member.vg_name.is_empty());
    assert!(probe(&MemSource::new(vec![0u8; 4096])).unwrap().is_none());
    assert!(probe(&MemSource::new(vec![0u8; 100])).unwrap().is_none());
}
