// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.
//! Volume groups `lvm` made, read back and compared with what the kernel read from the same
//! images (the SHA-256 of each volume, taken from `/dev/<vg>/<lv>`).
//!
//! The images are not kept in the repository. Point `DISK_ATLAS_LVM_FIXTURES` at a folder holding
//! `<case>-<n>.img` and `<case>.sha256`; without it the tests do nothing.

use std::path::PathBuf;
use std::sync::Arc;

use atlas_fs_core::io::block::{BlockSource, Slice};
use atlas_fs_core::io::file::FileSource;
use atlas_lvm::{Member, State, VolumeGroup, assemble, probe};
use sha2::{Digest, Sha256};

fn dir() -> Option<PathBuf> {
    std::env::var("DISK_ATLAS_LVM_FIXTURES")
        .ok()
        .map(PathBuf::from)
}

fn members(dir: &std::path::Path, case: &str) -> Vec<(Member, Arc<dyn BlockSource>)> {
    let mut found = raw_members(dir, case);
    // A PV that keeps no metadata copy joins the group whose metadata lists it.
    atlas_lvm::adopt_orphans(&mut found.iter_mut().map(|(m, _)| m).collect::<Vec<_>>());
    found
}

fn raw_members(dir: &std::path::Path, case: &str) -> Vec<(Member, Arc<dyn BlockSource>)> {
    (0..8)
        .map(|n| dir.join(format!("{case}-{n}.img")))
        .take_while(|path| path.exists())
        .filter_map(|path| {
            let mut source: Arc<dyn BlockSource> = Arc::new(FileSource::open(&path).unwrap());
            // The PV of this case lives in the first partition of a GPT disk.
            if case == "gptpv" {
                let len = source.len();
                source = Arc::new(Slice::new(source, 1 << 20, len - (2 << 20)).unwrap());
            }
            let member = probe(&*source).unwrap()?;
            Some((member, source))
        })
        .collect()
}

fn hash(source: &dyn BlockSource) -> String {
    let mut sha = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut at = 0u64;
    while at < source.len() {
        let n = usize::try_from((source.len() - at).min(buf.len() as u64)).unwrap();
        source.read_bulk(at, &mut buf[..n]).unwrap();
        sha.update(&buf[..n]);
        at += n as u64;
    }
    sha.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn group(dir: &std::path::Path, case: &str) -> VolumeGroup {
    let members = members(dir, case);
    assert!(!members.is_empty(), "{case}");
    assemble(&members).unwrap()
}

#[test]
fn lvm_volumes_match_what_lvm_says() {
    let Some(dir) = dir() else { return };
    // (case, volumes that must read and match, state)
    for (case, readable) in [
        ("lin2", 2),
        ("str2", 2),
        ("raid1", 1),
        ("mirror", 1),
        ("cow", 1),
        ("gptpv", 1),
        ("wrap", 1),
        ("twocopies", 1),
        ("nomda", 1),
    ] {
        let vg = group(&dir, case);
        assert_eq!(vg.state, State::Complete, "{case}");
        assert_eq!(vg.stale, 0, "{case}");
        let lines = std::fs::read_to_string(dir.join(format!("{case}.sha256"))).unwrap();
        let mut matched = 0;
        for line in lines.lines() {
            let (want, name) = line.split_once("  ").unwrap();
            let volume = vg.volumes.iter().find(|v| v.name == name);
            let Some(volume) = volume else { continue };
            let Some(source) = &volume.source else {
                continue;
            };
            assert_eq!(hash(&**source), want, "{case}/{name}");
            // What lvm made plain and whole may be written; mirrors, snapshot origins and a group
            // with a PV that keeps no metadata copy not.
            let plain = !matches!(case, "raid1" | "mirror" | "cow" | "nomda");
            assert_eq!(
                volume.read_only.is_none(),
                plain,
                "{case}/{name}: {:?}",
                volume.read_only
            );
            matched += 1;
        }
        assert_eq!(matched, readable, "{case}");
    }
}

#[test]
fn hidden_parts_are_not_listed_and_what_is_not_read_says_so() {
    let Some(dir) = dir() else { return };
    let names = |case| {
        group(&dir, case)
            .volumes
            .into_iter()
            .map(|v| (v.name, v.unavailable.is_none()))
            .collect::<Vec<_>>()
    };
    assert_eq!(names("raid1"), [("data".to_owned(), true)]);
    assert_eq!(names("mirror"), [("data".to_owned(), true)]);
    // The pool is not a volume; the thin volumes are listed and unavailable.
    assert_eq!(
        names("thin"),
        [("t1".to_owned(), false), ("snap1".to_owned(), false)]
    );
    assert_eq!(
        names("cow"),
        [("data".to_owned(), true), ("snap".to_owned(), false)]
    );
}

#[test]
fn a_damaged_metadata_copy_gives_way_to_the_other() {
    let Some(dir) = dir() else { return };
    let path = dir.join("twocopies-0.img");
    let mut bytes = std::fs::read(path).unwrap();
    // The first area is at 4 KiB; break its header checksum.
    bytes[4096] ^= 0xFF;
    let source: Arc<dyn BlockSource> =
        Arc::new(atlas_fs_core::io::block::MemSource::new(bytes.clone()));
    let member = probe(&*source).unwrap().unwrap();
    assert_eq!((member.copies, member.damaged_copies), (2, 1));
    assert_eq!(member.vg_name, "vgtwo");
    assert!(member.damage.is_none());
    let vg = assemble(&[(member, source)]).unwrap();
    assert_eq!(vg.volumes.len(), 1);
    assert!(vg.volumes[0].source.is_some());
    // Both broken: still a member, never a filesystem, and nothing to assemble.
    let last = bytes.len() - (1 << 20);
    bytes[last] ^= 0xFF;
    let source: Arc<dyn BlockSource> = Arc::new(atlas_fs_core::io::block::MemSource::new(bytes));
    let member = probe(&*source).unwrap().unwrap();
    assert!(member.damage.is_some());
    assert!(assemble(&[(member, source)]).is_err());
}

#[test]
fn a_missing_disk_leaves_a_degraded_group() {
    let Some(dir) = dir() else { return };
    let mut all = members(&dir, "lin2");
    all.remove(0);
    let vg = assemble(&all).unwrap();
    assert_eq!(vg.state, State::Degraded);
    assert_eq!((vg.pvs, vg.present, vg.missing.len()), (2, 1, 1));
    // `data` starts on the missing disk; `second` is entirely on the one that is there.
    let by_name = |name: &str| vg.volumes.iter().find(|v| v.name == name).unwrap();
    assert!(by_name("data").source.is_none());
    assert!(by_name("second").source.is_some());

    // A mirror loses a leg and still reads.
    let mut mirror = members(&dir, "raid1");
    mirror.remove(1);
    let vg = assemble(&mirror).unwrap();
    assert_eq!(vg.state, State::Degraded);
    assert!(vg.volumes[0].source.is_some());
}

#[test]
fn a_raid1_leg_still_being_rebuilt_is_not_read() {
    let Some(dir) = dir() else { return };
    let want = std::fs::read_to_string(dir.join("raid1.sha256")).unwrap();
    let want = want.lines().next().unwrap().split_once("  ").unwrap().0;
    let open = |bytes: &[Vec<u8>]| {
        let all: Vec<(Member, Arc<dyn BlockSource>)> = bytes
            .iter()
            .map(|b| {
                let source: Arc<dyn BlockSource> =
                    Arc::new(atlas_fs_core::io::block::MemSource::new(b.clone()));
                (probe(&*source).unwrap().unwrap(), source)
            })
            .collect();
        assemble(&all).unwrap()
    };
    let mut legs: Vec<Vec<u8>> = (0..2)
        .map(|n| std::fs::read(dir.join(format!("raid1-{n}.img"))).unwrap())
        .collect();
    // The metadata volume of each leg is the first extent after the 1 MiB of PV header, its
    // image the second; the device superblock keeps the rebuilt-up-to sector at byte 32.
    let mib = 1usize << 20;
    let whole = open(&legs);
    assert_eq!(hash(&*whole.volumes[0].source.clone().unwrap()), want);
    // Leg 0 is half rebuilt and holds stale bytes: the volume reads from leg 1 alone.
    legs[0][mib + 32..mib + 40].copy_from_slice(&4096u64.to_le_bytes());
    legs[0][2 * mib..2 * mib + 4096].fill(0xA5);
    let vg = open(&legs);
    assert_eq!(hash(&*vg.volumes[0].source.clone().unwrap()), want);
    // Both still rebuilding: nothing is trusted.
    legs[1][mib + 32..mib + 40].copy_from_slice(&4096u64.to_le_bytes());
    let vg = open(&legs);
    assert!(vg.volumes[0].source.is_none());
    assert!(vg.volumes[0].unavailable.is_some());
}
