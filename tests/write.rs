// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.
//! Writing through linear and striped volumes: every byte lands where the address formula below
//! says (written apart from the crate's own), nothing else on any disk changes, and a group or
//! volume that is not plainly safe gets no target.

use std::sync::Arc;

use atlas_fs_core::io::block::{BlockTarget, MemTarget};
use atlas_lvm::testing::{VG_ID, bare_pv, pv};
use atlas_lvm::{State, VolumeGroup, adopt_orphans, assemble_writable, probe};

const A: &str = "PVAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const B: &str = "PVBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
const MIB: usize = 1 << 20;
const SIZE: usize = 16 * MIB;
/// Where each PV's first extent starts, and one extent.
const PE_START: usize = MIB;
const EXTENT: usize = MIB;
const STRIPE: usize = 64 * 1024;

fn text(seqno: u64, vg_status: &str, volumes: &str) -> String {
    format!(
        r#"vg {{
id = "{VG_ID}"
seqno = {seqno}
status = [{vg_status}]
extent_size = 2048
physical_volumes {{
pv0 {{
id = "{A}"
pe_start = 2048
pe_count = 14
}}
pv1 {{
id = "{B}"
pe_start = 2048
pe_count = 14
}}
}}
logical_volumes {{
{volumes}
}}
}}
contents = "Text Format Volume Group"
version = 1
"#
    )
}

fn lv(name: &str, status: &str, segments: &str) -> String {
    format!("{name} {{\nid = \"CCCCCC-{name}\"\nstatus = [{status}]\n{segments}\n}}\n")
}

fn striped(n: u32, start: u64, count: u64, stripes: &str) -> String {
    let legs = stripes.matches("pv").count();
    format!(
        "segment{n} {{\nstart_extent = {start}\nextent_count = {count}\ntype = \"striped\"\n\
         stripe_count = {legs}\nstripe_size = 128\nstripes = [{stripes}]\n}}"
    )
}

const RW: &str = r#""READ", "WRITE""#;
const VISIBLE: &str = r#""READ", "WRITE", "VISIBLE""#;

/// `lin`: 3 extents at pv0 4.. then 2 at pv1 8..; `str`: 2+2 extents striped from pv0 0 and pv1 0.
fn plain() -> String {
    let lin = lv(
        "lin",
        VISIBLE,
        &format!(
            "{}\n{}",
            striped(1, 0, 3, r#""pv0", 4"#),
            striped(2, 3, 2, r#""pv1", 8"#)
        ),
    );
    let str = lv("str", VISIBLE, &striped(1, 0, 4, r#""pv0", 0, "pv1", 0"#));
    format!("{lin}{str}")
}

/// Where byte `at` of the named volume of [`plain`] is, as (disk, byte).
fn model(name: &str, at: usize) -> (usize, usize) {
    match name {
        "lin" if at < 3 * EXTENT => (0, PE_START + 4 * EXTENT + at),
        "lin" => (1, PE_START + 8 * EXTENT + at - 3 * EXTENT),
        _ => {
            let chunk = at / STRIPE;
            (chunk % 2, PE_START + chunk / 2 * STRIPE + at % STRIPE)
        }
    }
}

struct Set {
    disks: Vec<Arc<MemTarget>>,
    group: VolumeGroup,
}

fn open(disks: &[Vec<u8>]) -> Set {
    let disks: Vec<Arc<MemTarget>> = disks
        .iter()
        .map(|bytes| Arc::new(MemTarget::new(bytes.clone())))
        .collect();
    let mut members: Vec<_> = disks
        .iter()
        .map(|disk| {
            let target: Arc<dyn BlockTarget> = disk.clone();
            (probe(&*target).unwrap().expect("a PV"), target)
        })
        .collect();
    adopt_orphans(&mut members.iter_mut().map(|(m, _)| m).collect::<Vec<_>>());
    let group = assemble_writable(&members).expect("assembled");
    Set { disks, group }
}

fn disks(text: &str) -> Vec<Vec<u8>> {
    vec![pv(A, text, SIZE, 0xA1), pv(B, text, SIZE, 0xB2)]
}

#[test]
fn random_writes_land_where_the_model_says_and_nowhere_else() {
    let before = disks(&text(3, RW, &plain()));
    let set = open(&before);
    assert_eq!(set.group.volumes.len(), 2);
    let mut want = before.clone();
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % below as u64) as usize
    };
    for round in 0..600 {
        let volume = &set.group.volumes[next(2)];
        let target = volume.target.as_ref().expect("writable");
        let len = usize::try_from(volume.len).unwrap();
        // Short writes mostly, some over several stripes, some up to the very end.
        let size = 1 + next(if round % 5 == 0 { 3 * STRIPE } else { 4096 });
        let at = if round % 7 == 0 {
            len - size
        } else {
            next(len - size)
        };
        let bytes: Vec<u8> = (0..size).map(|i| (round + i) as u8).collect();
        target.write_at(at as u64, &bytes).unwrap();
        for (i, byte) in bytes.iter().enumerate() {
            let (disk, place) = model(&volume.name, at + i);
            want[disk][place] = *byte;
        }
        let mut back = vec![0u8; size];
        target.read_at(at as u64, &mut back).unwrap();
        assert!(back == bytes, "round {round}: read back");
        assert!(target.write_at((len - size + 1) as u64, &bytes).is_err());
    }
    for volume in &set.group.volumes {
        volume.target.as_ref().unwrap().flush().unwrap();
    }
    for (disk, want) in set.disks.iter().zip(&want) {
        assert!(disk.snapshot() == *want, "a byte outside the volumes moved");
    }
}

#[test]
fn a_group_that_is_not_whole_and_current_is_not_written() {
    let whole = disks(&text(3, RW, &plain()));
    let ok = open(&whole).group;
    assert!(
        ok.volumes
            .iter()
            .all(|v| v.target.is_some() && v.read_only.is_none())
    );

    let none = |group: &VolumeGroup, why: &str| {
        assert!(!group.volumes.is_empty(), "{why}");
        for v in &group.volumes {
            assert!(
                v.target.is_none() && v.read_only.is_some(),
                "{why}: {}",
                v.name
            );
        }
    };
    // One disk missing.
    none(&open(&whole[..1]).group, "missing");
    // One disk with older metadata.
    let mut stale = whole.clone();
    stale[1] = pv(B, &text(2, RW, &plain()), SIZE, 0xB2);
    none(&open(&stale).group, "stale");
    // A disk with no metadata copy, placed by the other's text alone: whole and current as far
    // as anything shows, but that text may be an old copy and the disk since moved elsewhere.
    let mut bare = whole.clone();
    bare[1] = bare_pv(B, SIZE, 0xB2);
    let adopted = open(&bare).group;
    assert_eq!(adopted.state, State::Complete);
    assert!(adopted.volumes.iter().all(|v| v.source.is_some()));
    none(&adopted, "no metadata copy");
    // The same physical volume twice.
    let mut twice = whole.clone();
    twice.push(whole[0].clone());
    none(&open(&twice).group, "twice");
    // Marked read-only, or exported.
    for status in [r#""READ""#, r#""READ", "WRITE", "EXPORTED""#] {
        none(&open(&disks(&text(3, status, &plain()))).group, status);
    }
    // Two volumes on the same extents.
    let clash = lv("clash", VISIBLE, &striped(1, 0, 2, r#""pv0", 5"#));
    let both = format!("{}{clash}", plain());
    none(&open(&disks(&text(3, RW, &both))).group, "overlap");
}

#[test]
fn a_volume_that_others_build_on_or_that_is_not_plain_is_not_written() {
    let origin = lv("data", VISIBLE, &striped(1, 0, 2, r#""pv0", 0"#));
    let cow = lv("cow", RW, &striped(1, 0, 1, r#""pv0", 2"#));
    let snapshot = lv(
        "snapshot0",
        VISIBLE,
        "segment1 {\nstart_extent = 0\nextent_count = 2\ntype = \"snapshot\"\n\
         chunk_size = 8\norigin = \"data\"\ncow_store = \"cow\"\n}",
    );
    let locked = lv(
        "locked",
        r#""READ", "WRITE", "VISIBLE", "LOCKED""#,
        &striped(1, 0, 1, r#""pv0", 3"#),
    );
    let readonly = lv(
        "readonly",
        r#""READ", "VISIBLE""#,
        &striped(1, 0, 1, r#""pv0", 4"#),
    );
    let based = lv("base", VISIBLE, &striped(1, 0, 1, r#""pv0", 5"#));
    let user = lv(
        "user",
        VISIBLE,
        "segment1 {\nstart_extent = 0\nextent_count = 1\ntype = \"cache\"\norigin = \"base\"\n}",
    );
    let fine = lv("fine", VISIBLE, &striped(1, 0, 1, r#""pv1", 0"#));
    let volumes = format!("{origin}{cow}{snapshot}{locked}{readonly}{based}{user}{fine}");
    let group = open(&disks(&text(3, RW, &volumes))).group;
    for v in &group.volumes {
        let why = v.read_only.as_deref().unwrap_or("");
        assert_eq!(v.target.is_some(), v.name == "fine", "{}: {why}", v.name);
        assert_eq!(why.is_empty(), v.name == "fine", "{}", v.name);
    }
    let data = group.volumes.iter().find(|v| v.name == "data").unwrap();
    assert!(data.source.is_some(), "the origin still reads");
    assert!(data.read_only.as_ref().unwrap().contains("snapshot"));
}

#[test]
fn a_map_that_reaches_the_metadata_or_splits_sectors_is_not_written() {
    // Extents that start inside the metadata area: the disk's header says data starts at 1 MiB.
    let early = text(3, RW, &plain()).replace("pe_start = 2048", "pe_start = 8");
    let group = open(&disks(&early)).group;
    assert!(!group.volumes.is_empty());
    assert!(group.volumes.iter().all(|v| v.target.is_none()));
    // A stripe of 1.5 KiB does not divide the legs.
    let odd = text(3, RW, &plain()).replace("stripe_size = 128", "stripe_size = 3");
    let group = open(&disks(&odd)).group;
    for v in &group.volumes {
        assert_eq!(v.target.is_some(), v.name == "lin", "{}", v.name);
    }
}

#[test]
fn metadata_that_names_a_disk_twice_or_splits_extents_unevenly_is_not_written() {
    // pv1 given the identifier of pv0: both names reach disk A, and an overlap between the two
    // would look like two different disks.
    let clash_a = lv("a", VISIBLE, &striped(1, 0, 2, r#""pv0", 5"#));
    let clash_b = lv("b", VISIBLE, &striped(1, 0, 2, r#""pv1", 5"#));
    let both = format!("{clash_a}{clash_b}");
    let same = text(3, RW, &both).replace(&format!("id = \"{B}\""), &format!("id = \"{A}\""));
    let group = open(&disks(&same)).group;
    assert!(!group.volumes.is_empty());
    assert!(group.volumes.iter().all(|v| v.target.is_none()));
    // 3 extents over 2 stripes: no whole extent per leg, so the volume is not even offered.
    let uneven = lv("odd", VISIBLE, &striped(1, 0, 3, r#""pv0", 0, "pv1", 0"#));
    let group = open(&disks(&text(3, RW, &uneven))).group;
    assert!(group.volumes[0].source.is_none() && group.volumes[0].target.is_none());
}
