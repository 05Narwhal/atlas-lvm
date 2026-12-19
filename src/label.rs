// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! A physical volume: the label in one of the first four sectors, the PV header after it, and the
//! metadata areas the header lists, each holding the volume group's text metadata in a circular
//! buffer. A PV may carry several copies; the newest valid one speaks for it.

use std::sync::Arc;

use atlas_fs_core::error::Result;
use atlas_fs_core::io::block::BlockSource;

use crate::crc::crc;
use crate::text;

const SECTOR: u64 = 512;
const LABEL: &[u8; 8] = b"LABELONE";
const KIND: &[u8; 8] = b"LVM2 001";
const MDA_MAGIC: &[u8; 16] = b" LVM2 x[5A%r0N*>";
/// The metadata text of a real volume group is a few hundred kilobytes at most.
const MAX_TEXT: u64 = 8 * 1024 * 1024;
const MAX_AREAS: usize = 8;

/// A physical volume, as its label and metadata areas describe it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Member {
    /// The PV's identifier, 32 characters without dashes.
    pub pv_uuid: String,
    /// The volume group it belongs to; empty for a PV in no group.
    pub vg_name: String,
    /// The volume group's identifier, 32 characters without dashes; empty for none.
    pub vg_uuid: String,
    /// The group's metadata sequence number in the newest valid copy on this PV.
    pub seqno: u64,
    /// The device size the PV header records, in bytes.
    pub device_size: u64,
    /// Where the label is on the device, in bytes.
    pub super_offset: u64,
    /// Metadata areas on this PV.
    pub copies: u32,
    /// Of those, areas whose header or text does not hold up.
    pub damaged_copies: u32,
    /// The newest valid metadata text on this PV (empty for none).
    pub metadata: Arc<str>,
    /// Why this PV cannot be trusted, if it cannot (a damaged member is still a member).
    pub damage: Option<&'static str>,
    /// The metadata areas as the PV header lists them: (offset, size), a size of 0 reaching to
    /// the end of the device. Nothing writes through a volume into one.
    pub(crate) areas: Vec<(u64, u64)>,
    /// Where the PV header says the data area starts.
    pub(crate) data_start: Option<u64>,
}

fn le32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn le64(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        bytes.get(at..at.checked_add(8)?)?.try_into().ok()?,
    ))
}

fn read(source: &dyn BlockSource, offset: u64, len: u64) -> Result<Option<Vec<u8>>> {
    match offset.checked_add(len) {
        Some(end) if end <= source.len() => {}
        _ => return Ok(None),
    }
    let Ok(size) = usize::try_from(len) else {
        return Ok(None);
    };
    let mut buf = vec![0u8; size];
    source.read_at(offset, &mut buf)?;
    Ok(Some(buf))
}

/// Removes the dashes LVM puts into identifiers.
pub(crate) fn compact(id: &str) -> String {
    id.chars().filter(|c| *c != '-').collect()
}

/// Whether `bytes` carry the checksum stored for them. A fuzz run (`--cfg fuzzing`) takes any
/// checksum, so that mutations reach the parser behind it.
fn sum_holds(stored: Option<u32>, bytes: Option<&[u8]>) -> bool {
    cfg!(fuzzing) || stored == bytes.map(crc)
}

/// The PV `source` is, if it is one. `Ok(None)` for anything else; an error only when reading
/// fails.
pub fn probe(source: &dyn BlockSource) -> Result<Option<Member>> {
    let Some(head) = read(source, 0, 4 * SECTOR)? else {
        return Ok(None);
    };
    for sector in 0..4u64 {
        let Some(at) = usize::try_from(sector.saturating_mul(SECTOR)).ok() else {
            continue;
        };
        let Some(label) = head.get(at..at.saturating_add(512)) else {
            continue;
        };
        if label.get(..8) != Some(&LABEL[..]) || label.get(24..32) != Some(&KIND[..]) {
            continue;
        }
        // The label names its own sector: a copy of a label elsewhere is not this one.
        if le64(label, 8) != Some(sector) {
            continue;
        }
        if !sum_holds(le32(label, 16), label.get(20..)) {
            continue;
        }
        if let Some(member) = parse_header(source, label, sector.saturating_mul(SECTOR))? {
            return Ok(Some(member));
        }
    }
    Ok(None)
}

fn parse_header(source: &dyn BlockSource, label: &[u8], at: u64) -> Result<Option<Member>> {
    let Some(header) = le32(label, 20)
        .and_then(|o| usize::try_from(o).ok())
        .and_then(|o| label.get(o..))
    else {
        return Ok(None);
    };
    let Some(uuid) = header
        .get(..32)
        .filter(|u| u.iter().all(u8::is_ascii_alphanumeric))
    else {
        return Ok(None);
    };
    let pv_uuid = String::from_utf8_lossy(uuid).into_owned();
    let device_size = le64(header, 32).unwrap_or(0);
    // Pairs of (offset, size): data areas until a zero pair, then metadata areas until one.
    let mut pos: usize = 40;
    let mut lists: [Vec<(u64, u64)>; 2] = [Vec::new(), Vec::new()];
    for list in &mut lists {
        while let (Some(offset), Some(size)) =
            (le64(header, pos), le64(header, pos.saturating_add(8)))
        {
            pos = pos.saturating_add(16);
            if offset == 0 && size == 0 {
                break;
            }
            if list.len() < MAX_AREAS {
                list.push((offset, size));
            }
        }
    }
    let [data, areas] = lists;
    let mut member = Member {
        pv_uuid,
        vg_name: String::new(),
        vg_uuid: String::new(),
        seqno: 0,
        device_size,
        super_offset: at,
        copies: u32::try_from(areas.len()).unwrap_or(u32::MAX),
        damaged_copies: 0,
        metadata: Arc::from(""),
        damage: None,
        areas: areas.clone(),
        data_start: data.first().map(|(offset, _)| *offset),
    };
    let mut best: Option<(u64, String, String, String)> = None;
    for (offset, size) in areas {
        match read_area(source, offset, size)? {
            Area::Empty => {}
            Area::Damaged => member.damaged_copies = member.damaged_copies.saturating_add(1),
            Area::Text(text) => {
                let Some((name, id, seqno)) = summary(&text) else {
                    member.damaged_copies = member.damaged_copies.saturating_add(1);
                    continue;
                };
                if best.as_ref().is_none_or(|(have, ..)| seqno > *have) {
                    best = Some((seqno, name, id, text));
                }
            }
        }
    }
    if let Some((seqno, name, id, text)) = best {
        member.seqno = seqno;
        member.vg_name = name;
        member.vg_uuid = id;
        member.metadata = Arc::from(text);
    } else if member.copies > 0 && member.damaged_copies == member.copies {
        member.damage = Some("no metadata area holds up");
    }
    Ok(Some(member))
}

/// The group's name, identifier and sequence number from its metadata text.
fn summary(text: &str) -> Option<(String, String, u64)> {
    let root = text::parse(text)?;
    let (name, vg) = root.sections().next()?;
    Some((
        name.to_owned(),
        compact(vg.str("id")?),
        crate::vg::seqno_of(vg)?,
    ))
}

enum Area {
    /// A header with no metadata in it (a PV not yet in a group).
    Empty,
    Damaged,
    Text(String),
}

fn read_area(source: &dyn BlockSource, offset: u64, size: u64) -> Result<Area> {
    // A size of 0 means "to the end of the device".
    let size = if size == 0 {
        source.len().saturating_sub(offset)
    } else {
        size
    };
    if size < SECTOR {
        return Ok(Area::Damaged);
    }
    let Some(header) = read(source, offset, SECTOR)? else {
        return Ok(Area::Damaged);
    };
    if !sum_holds(le32(&header, 0), header.get(4..))
        || header.get(4..20) != Some(&MDA_MAGIC[..])
        || le32(&header, 20) != Some(1)
        || le64(&header, 24) != Some(offset)
        || le64(&header, 32) != Some(size)
    {
        return Ok(Area::Damaged);
    }
    // The first entry; flag bit 0 means "ignored".
    let (Some(raw_offset), Some(raw_size), Some(raw_sum), Some(flags)) = (
        le64(&header, 40),
        le64(&header, 48),
        le32(&header, 56),
        le32(&header, 60),
    ) else {
        return Ok(Area::Damaged);
    };
    if (raw_offset == 0 && raw_size == 0) || flags & 1 != 0 {
        return Ok(Area::Empty);
    }
    if raw_size == 0 || raw_size > MAX_TEXT || raw_offset < SECTOR || raw_offset >= size {
        return Ok(Area::Damaged);
    }
    // The text may wrap: the rest continues right after the header.
    let first = raw_size.min(size.saturating_sub(raw_offset));
    let rest = raw_size.saturating_sub(first);
    if rest > size.saturating_sub(SECTOR) {
        return Ok(Area::Damaged);
    }
    let Some(start) = offset.checked_add(raw_offset) else {
        return Ok(Area::Damaged);
    };
    let Some(mut text) = read(source, start, first)? else {
        return Ok(Area::Damaged);
    };
    if rest > 0 {
        let Some(more) = offset
            .checked_add(SECTOR)
            .map(|at| read(source, at, rest))
            .transpose()?
            .flatten()
        else {
            return Ok(Area::Damaged);
        };
        text.extend_from_slice(&more);
    }
    if !sum_holds(Some(raw_sum), Some(&text)) {
        return Ok(Area::Damaged);
    }
    while text.last() == Some(&0) {
        text.pop();
    }
    Ok(match String::from_utf8(text) {
        Ok(text) => Area::Text(text),
        Err(_) => Area::Damaged,
    })
}
