// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! LVM2: finding a physical volume's label, reading the volume group's text metadata from its
//! metadata areas, and putting the logical volumes together on any
//! [`BlockSource`](atlas_fs_core::io::block::BlockSource).
//!
//! The layouts follow the public LVM2 metadata descriptions and were checked against volume
//! groups made by `lvm` 2.03; no LVM2 or kernel source was read.
//!
//! - [`probe`] says whether a device or partition is a physical volume. A PV must never be
//!   mounted as a filesystem or written as one.
//! - [`assemble`] puts the PVs of one group together and builds each visible logical volume.
//! - [`assemble_writable`] does the same over targets and gives each healthy linear or striped
//!   volume one too. A write reaches that volume's own extents and nothing else; LVM's metadata
//!   is never changed.
//!
//! The guide below covers each topic.
#![doc = include_str!("../docs/guide.md")]
// On-disk values are hostile: no unchecked arithmetic, casts or indexing. CI denies warnings, so
// each lint is also the clippy gate. Unit tests are exempt.
#![warn(
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::unwrap_used
)]
#![cfg_attr(
    test,
    allow(
        clippy::arithmetic_side_effects,
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss,
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic,
        clippy::unwrap_used
    )
)]

mod capabilities;
mod crc;
mod group;
mod label;
mod mapped;
mod text;
mod vg;

/// Hand-built physical volumes, for tests here and in callers.
#[cfg(any(test, feature = "test-util"))]
pub mod testing;

pub use capabilities::CAPABILITIES;
pub use group::{State, Volume, VolumeGroup, assemble, assemble_writable};
pub use label::{Member, adopt_orphans, probe};
