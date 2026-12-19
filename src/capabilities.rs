// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.
//! What this crate can do, as data (Y5 A1). The README table is generated from it;
//! `tests/capabilities.rs` fails when the two drift apart.

use atlas_fs_core::capability::{Capabilities, Cell, Feature as F, Kind, Level as L};

const LVM_READ: &[Cell] = &[
    Cell::new(F::ReadData, L::GeneratedImages)
        .proof("test:lvm_volumes_match_what_lvm_says")
        .note("linear, striped, legacy mirror and raid1 volumes, degraded mirrors too, a raid1 leg still being rebuilt skipped; thin pools and snapshots are listed, not read"),
    Cell::new(F::MultiDevice, L::GeneratedImages)
        .proof("test:lvm_volumes_match_what_lvm_says")
        .note("groups across several physical volumes; a missing one is named"),
    Cell::new(F::Check, L::GeneratedImages)
        .proof("test:a_damaged_metadata_copy_gives_way_to_the_other")
        .note("label, area header and text checksums; the newest valid copy; extents checked against the disk"),
];

const LVM_WRITE: &[Cell] = &[Cell::new(F::Overwrite, L::GeneratedImages)
    .proof("test:random_writes_land_where_the_model_says_and_nowhere_else")
    .note("linear and striped volumes of a complete, current group, into the volume's own extents; mirrors, snapshots and their origins stay read only, as does a group whose metadata names a disk or volume twice, or with a PV that keeps no metadata copy; LVM's metadata is never changed")];

/// What this crate reads and writes, per feature, and how each is known.
pub const CAPABILITIES: &[Capabilities] =
    &[Capabilities::new("lvm2", "LVM2", Kind::Layer, LVM_READ, LVM_WRITE).crate_name("atlas-lvm")];
