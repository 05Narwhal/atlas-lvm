// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! A physical volume: the label in one of the first four sectors, the PV header after it, and the
//! metadata areas the header lists, each holding the volume group's text metadata in a circular
//! buffer. A PV may carry several copies; the newest valid one speaks for it.

use std::collections::BTreeMap;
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
    /// Of those, areas with no text that are not flagged ignored.
    pub(crate) blank_copies: u32,
    /// Placed in its group by another PV's metadata alone ([`adopt_orphans`]).
    pub(crate) adopted: bool,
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

impl Member {
    /// A PV that says nothing of its group: no metadata copy of its own (`pvcreate
    /// --pvmetadatacopies 0`, or every area flagged ignored) and no damage. A blank area that is
    /// not ignored does say something: the PV is in no group.
    fn names_no_group(&self) -> bool {
        self.vg_uuid.is_empty()
            && self.damage.is_none()
            && self.damaged_copies == 0
            && self.blank_copies == 0
    }
}

/// Places every PV that keeps no metadata copy of its own in the group whose metadata lists its
/// identifier, as LVM itself finds it; it then reads as a member of that group at the group's
/// sequence number. `members` is every PV at hand, whatever group it is in.
///
/// Only the newest sound metadata of each group counts, and a PV that two groups list stays out:
/// an old copy of a disk must not pull a PV into a group it has since left. With the other group
/// not at hand nothing can show that, so a group with such a PV is read and never written.
pub fn adopt_orphans(members: &mut [&mut Member]) {
    if !members.iter().any(|m| m.names_no_group()) {
        return;
    }
    let mut newest: BTreeMap<String, Member> = BTreeMap::new();
    for member in members.iter() {
        if member.vg_uuid.is_empty() || member.damage.is_some() || member.metadata.is_empty() {
            continue;
        }
        if newest
            .get(&member.vg_uuid)
            .is_none_or(|have| have.seqno < member.seqno)
        {
            newest.insert(member.vg_uuid.clone(), (**member).clone());
        }
    }
    let groups: Vec<(&Member, crate::vg::Vg)> = newest
        .values()
        .filter_map(|holder| {
            let root = text::parse(&holder.metadata)?;
            Some((holder, crate::vg::from_text(&root)?))
        })
        .collect();
    for orphan in members.iter_mut().filter(|m| m.names_no_group()) {
        let mut claims = groups
            .iter()
            .filter(|(_, vg)| vg.pvs.iter().any(|pv| pv.id == orphan.pv_uuid));
        if let (Some((holder, _)), None) = (claims.next(), claims.next()) {
            orphan.vg_name.clone_from(&holder.vg_name);
            orphan.vg_uuid.clone_from(&holder.vg_uuid);
            orphan.seqno = holder.seqno;
            orphan.adopted = true;
        }
    }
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
        blank_copies: 0,
        adopted: false,
        metadata: Arc::from(""),
        damage: None,
        areas: areas.clone(),
        data_start: data.first().map(|(offset, _)| *offset),
    };
    let mut best: Option<(u64, String, String, String)> = None;
    for (offset, size) in areas {
        match read_area(source, offset, size)? {
            Area::Blank => member.blank_copies = member.blank_copies.saturating_add(1),
            Area::Ignored => {}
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
    /// A header with no metadata in it (a PV not in any group).
    Blank,
    /// An area flagged "ignored": the group's metadata is kept elsewhere.
    Ignored,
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
    if flags & 1 != 0 {
        return Ok(Area::Ignored);
    }
    if raw_offset == 0 && raw_size == 0 {
        return Ok(Area::Blank);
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

#[cfg(test)]
mod tests {
    use atlas_fs_core::io::block::MemSource;

    use super::*;
    use crate::testing::{VG_ID, bare_pv, pv, text};

    const A: &str = "PVAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const B: &str = "PVBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
    const C: &str = "PVCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC";

    fn probed(image: Vec<u8>) -> Member {
        probe(&MemSource::new(image)).unwrap().unwrap()
    }

    fn holder(seqno: u64, ids: [&str; 2], vg_id: &str) -> Member {
        let text = text(seqno, ids, 2, 2).replace(VG_ID, vg_id);
        probed(pv(ids[0], &text, 16 << 20, 0))
    }

    fn without_area(id: &str) -> Member {
        probed(bare_pv(id, 16 << 20, 0))
    }

    /// A PV whose one area holds no text: `flags` 1 marks it ignored.
    fn blank_area(id: &str, flags: u32) -> Member {
        let mut disk = pv(id, "", 16 << 20, 0);
        let area = &mut disk[4096..4096 + 512];
        area[40..64].fill(0);
        area[60..64].copy_from_slice(&flags.to_le_bytes());
        let sum = crc(&area[4..]);
        area[..4].copy_from_slice(&sum.to_le_bytes());
        probed(disk)
    }

    fn adopted(orphan: &Member, holders: &[&Member]) -> String {
        let mut all: Vec<Member> = holders.iter().map(|m| (*m).clone()).collect();
        all.push(orphan.clone());
        adopt_orphans(&mut all.iter_mut().collect::<Vec<_>>());
        all.pop().unwrap().vg_uuid
    }

    #[test]
    fn a_pv_with_no_metadata_copy_joins_the_group_that_lists_it() {
        let current = holder(3, [A, B], VG_ID);
        assert_eq!(current.vg_uuid.len(), 32);
        let orphan = without_area(B);
        assert_eq!((orphan.copies, orphan.vg_uuid.as_str()), (0, ""));
        assert_eq!(adopted(&orphan, &[&current]), current.vg_uuid);
        assert_eq!(adopted(&blank_area(B, 1), &[&current]), current.vg_uuid);

        let mut all = [current.clone(), orphan.clone()];
        adopt_orphans(&mut all.iter_mut().collect::<Vec<_>>());
        assert_eq!((all[1].seqno, all[1].vg_name.as_str()), (3, "vg"));
    }

    #[test]
    fn a_pv_is_not_pulled_into_a_group_that_may_not_have_it() {
        let current = holder(3, [A, B], VG_ID);
        // Not listed; damaged; or with a blank area of its own, which says "in no group".
        assert_eq!(adopted(&without_area(C), &[&current]), "");
        let mut hurt = without_area(B);
        hurt.damage = Some("damaged");
        assert_eq!(adopted(&hurt, &[&current]), "");
        assert_eq!(adopted(&blank_area(B, 0), &[&current]), "");
        assert_eq!(adopted(&without_area(B), &[&without_area(A)]), "");

        // An old copy of the group's metadata lists it, the newer one no longer does.
        let newer = holder(4, [A, C], VG_ID);
        assert_eq!(adopted(&without_area(B), &[&current, &newer]), "");
        assert_eq!(adopted(&without_area(B), &[&newer, &current]), "");
        // Two groups claim it.
        let other = holder(9, [C, B], "DDDDDD-DDDD-DDDD-DDDD-DDDD-DDDD-DDDDDD");
        assert_eq!(adopted(&without_area(B), &[&current, &other]), "");
    }
}
