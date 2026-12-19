// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! The volume group described by one copy of the metadata text, with every size in bytes.

use crate::label::compact;
use crate::text::{Node, Value};

const SECTOR: u64 = 512;
const MAX_PVS: usize = 1024;
const MAX_LVS: usize = 20_000;
const MAX_SEGMENTS: usize = 10_000;
const MAX_STRIPES: usize = 256;

#[derive(Debug, Clone)]
pub(crate) struct Pv {
    pub(crate) name: String,
    /// Without dashes.
    pub(crate) id: String,
    /// Where the first extent starts on the device.
    pub(crate) pe_start: u64,
    pub(crate) pe_count: u64,
}

#[derive(Debug, Clone)]
pub(crate) enum Kind {
    /// `stripes` entries of (PV name, first extent); one entry is a linear volume.
    Striped {
        stripe_bytes: u64,
        stripes: Vec<(String, u64)>,
    },
    /// Legacy mirror: (image LV, extent offset into it).
    Mirror(Vec<(String, u64)>),
    /// `raid1`: the image LVs, the metadata ones left out.
    Raid1(Vec<String>),
    ThinPool,
    Thin,
    /// An old-style snapshot: the origin volume and the volume holding its changed chunks.
    Snapshot {
        origin: String,
        cow: String,
    },
    Other(String),
}

#[derive(Debug, Clone)]
pub(crate) struct Segment {
    pub(crate) start_extent: u64,
    pub(crate) extent_count: u64,
    pub(crate) kind: Kind,
    /// Every string the segment holds but its type: what else it is built on is among them.
    pub(crate) names: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct Lv {
    pub(crate) name: String,
    pub(crate) id: String,
    pub(crate) visible: bool,
    /// The metadata lets it be written.
    pub(crate) writable: bool,
    /// It is being moved or changed: `lvm` locks it.
    pub(crate) locked: bool,
    pub(crate) segments: Vec<Segment>,
}

#[derive(Debug, Clone)]
pub(crate) struct Vg {
    pub(crate) name: String,
    pub(crate) id: String,
    pub(crate) seqno: u64,
    pub(crate) extent_bytes: u64,
    pub(crate) status: Vec<String>,
    /// Set for a group shared between hosts.
    pub(crate) lock_type: Option<String>,
    pub(crate) pvs: Vec<Pv>,
    pub(crate) lvs: Vec<Lv>,
}

/// Reads the group out of the parsed text, or `None` when it is incomplete or over a limit.
pub(crate) fn from_text(root: &Node) -> Option<Vg> {
    let (name, vg) = root.sections().next()?;
    let extent_bytes = vg.uint("extent_size")?.checked_mul(SECTOR)?;
    if extent_bytes == 0 {
        return None;
    }
    let mut pvs = Vec::new();
    for (pv_name, pv) in vg.section("physical_volumes")?.sections() {
        if pvs.len() >= MAX_PVS {
            return None;
        }
        pvs.push(Pv {
            name: pv_name.to_owned(),
            id: compact(pv.str("id")?),
            pe_start: pv.uint("pe_start")?.checked_mul(SECTOR)?,
            pe_count: pv.uint("pe_count")?,
        });
    }
    let mut lvs = Vec::new();
    // A group with no volumes has no section for them.
    if let Some(section) = vg.section("logical_volumes") {
        for (lv_name, lv) in section.sections() {
            if lvs.len() >= MAX_LVS {
                return None;
            }
            lvs.push(lv_from(lv_name, lv)?);
        }
    }
    Some(Vg {
        name: name.to_owned(),
        id: compact(vg.str("id")?),
        seqno: seqno_of(vg)?,
        extent_bytes,
        status: vg
            .strings("status")
            .into_iter()
            .map(str::to_owned)
            .collect(),
        lock_type: vg.str("lock_type").map(str::to_owned),
        pvs,
        lvs,
    })
}

/// The sequence number: absent counts as 0, negative is nonsense.
pub(crate) fn seqno_of(vg: &Node) -> Option<u64> {
    vg.int("seqno").map_or(Some(0), |n| u64::try_from(n).ok())
}

fn lv_from(name: &str, lv: &Node) -> Option<Lv> {
    let mut segments = Vec::new();
    for (key, segment) in lv.sections() {
        if !key.starts_with("segment") {
            continue;
        }
        if segments.len() >= MAX_SEGMENTS {
            return None;
        }
        segments.push(segment_from(segment)?);
    }
    segments.sort_by_key(|s: &Segment| s.start_extent);
    let status = lv.strings("status");
    let locked = status
        .iter()
        .chain(lv.strings("flags").iter())
        .any(|flag| matches!(*flag, "LOCKED" | "PVMOVE"));
    Some(Lv {
        name: name.to_owned(),
        id: compact(lv.str("id")?),
        visible: status.contains(&"VISIBLE"),
        writable: status.contains(&"WRITE"),
        locked,
        segments,
    })
}

fn pairs(list: &[Value]) -> Option<Vec<(String, u64)>> {
    if list.len() > MAX_STRIPES.checked_mul(2)? {
        return None;
    }
    let mut out = Vec::new();
    for pair in list.chunks(2) {
        let [Value::Str(name), Value::Int(at)] = pair else {
            return None;
        };
        out.push((name.clone(), u64::try_from(*at).ok()?));
    }
    Some(out)
}

fn segment_from(segment: &Node) -> Option<Segment> {
    let kind = match segment.str("type")? {
        "striped" => {
            let stripes = pairs(segment.list("stripes")?)?;
            let count = segment.uint("stripe_count").unwrap_or(1);
            if stripes.is_empty() || u64::try_from(stripes.len()).ok()? != count {
                return None;
            }
            Kind::Striped {
                stripe_bytes: segment
                    .uint("stripe_size")
                    .unwrap_or(0)
                    .checked_mul(SECTOR)?,
                stripes,
            }
        }
        "mirror" => Kind::Mirror(pairs(segment.list("mirrors")?)?),
        "raid1" => {
            let raids = segment.list("raids")?;
            if raids.len() > MAX_STRIPES.checked_mul(2)? {
                return None;
            }
            // Pairs of (metadata LV, image LV).
            let images = raids
                .iter()
                .enumerate()
                .filter(|(index, _)| index % 2 == 1)
                .filter_map(|(_, v)| match v {
                    Value::Str(s) => Some(s.clone()),
                    _ => None,
                })
                .collect();
            Kind::Raid1(images)
        }
        "thin-pool" => Kind::ThinPool,
        "thin" => Kind::Thin,
        "snapshot" => Kind::Snapshot {
            origin: segment.str("origin")?.to_owned(),
            cow: segment.str("cow_store")?.to_owned(),
        },
        other => Kind::Other(other.to_owned()),
    };
    let mut names = Vec::new();
    segment.collect_strings("type", &mut names);
    Some(Segment {
        start_extent: segment.uint("start_extent")?,
        extent_count: segment.uint("extent_count")?,
        kind,
        names,
    })
}
