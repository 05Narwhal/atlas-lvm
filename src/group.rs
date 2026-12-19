// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Putting the physical volumes of one group together and building each logical volume.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use atlas_fs_core::error::{Error, Result};
use atlas_fs_core::io::block::{BlockSource, BlockTarget};

use crate::label::Member;
use crate::mapped::{Leg, Map, Mapped, Seg};
use crate::text;
use crate::vg::{Kind, Lv, Vg, from_text};

/// Volumes inside volumes (a mirror's legs, a pool's parts) go this deep and no further.
const MAX_DEPTH: usize = 8;

/// How complete a group is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum State {
    /// Every physical volume is present.
    Complete,
    /// Some are missing; volumes that do not need them still read.
    Degraded,
    /// The group's metadata cannot be read; see [`VolumeGroup::why_unreadable`].
    Unreadable,
}

/// One logical volume a user sees.
#[non_exhaustive]
pub struct Volume {
    /// Its name.
    pub name: String,
    /// Its identifier, without dashes.
    pub uuid: String,
    /// Its size in bytes.
    pub len: u64,
    /// How it is laid out: "linear", "striped", "mirror", "RAID 1", "thin", "snapshot" or the
    /// segment type's own name.
    pub layout: String,
    /// Its bytes, when it can be read.
    pub source: Option<Arc<dyn BlockSource>>,
    /// Why it cannot be read, when `source` is `None`.
    pub unavailable: Option<String>,
    /// Its bytes for writing: set by [`assemble_writable`] for a volume that may be written.
    pub target: Option<Arc<dyn BlockTarget>>,
    /// Why it may not be written. `None` for a linear or striped volume of a complete, current
    /// and healthy group, which is what [`assemble_writable`] gives a target.
    pub read_only: Option<String>,
}

/// A volume group put together from the physical volumes at hand.
#[non_exhaustive]
pub struct VolumeGroup {
    /// The group's name.
    pub name: String,
    /// Its identifier, without dashes.
    pub uuid: String,
    /// The sequence number of the metadata used.
    pub seqno: u64,
    /// The size of one extent in bytes.
    pub extent_bytes: u64,
    /// Physical volumes the metadata lists.
    pub pvs: u32,
    /// Of those, the ones at hand.
    pub present: u32,
    /// Physical volumes at hand whose metadata is older than the one used.
    pub stale: u32,
    /// Identifiers of the missing physical volumes, without dashes.
    pub missing: Vec<String>,
    /// Complete, degraded or unreadable.
    pub state: State,
    /// Why, when [`State::Unreadable`].
    pub why_unreadable: Option<String>,
    /// Set when the group is shared between hosts or marked exported: reading is fine, writing is not.
    pub shared: bool,
    /// The visible volumes, in metadata order. Parts of mirrors and pools are not listed.
    pub volumes: Vec<Volume>,
}

fn unreadable(member: &Member, why: &str) -> VolumeGroup {
    VolumeGroup {
        name: member.vg_name.clone(),
        uuid: member.vg_uuid.clone(),
        seqno: member.seqno,
        extent_bytes: 0,
        pvs: 0,
        present: 0,
        stale: 0,
        missing: Vec::new(),
        state: State::Unreadable,
        why_unreadable: Some(why.to_owned()),
        shared: false,
        volumes: Vec::new(),
    }
}

/// One physical volume at hand.
struct Disk<'a> {
    member: &'a Member,
    source: Arc<dyn BlockSource>,
    target: Option<Arc<dyn BlockTarget>>,
}

/// Assembles the group `members` belong to, for reading. They must all carry the same group
/// identifier; a physical volume seen twice (a disk and an image of it) counts once.
pub fn assemble(members: &[(Member, Arc<dyn BlockSource>)]) -> Result<VolumeGroup> {
    let disks: Vec<Disk<'_>> = members
        .iter()
        .map(|(member, source)| Disk {
            member,
            source: Arc::clone(source),
            target: None,
        })
        .collect();
    build_group(&disks)
}

/// The same, with a [`Volume::target`] for every volume that may be written: a linear or striped
/// volume of a group whose physical volumes are all there, each once, with the same current and
/// undamaged metadata. Anything else is left without one and says why in [`Volume::read_only`].
///
/// The caller must have the devices to itself: nothing here can tell that a host has the group
/// active.
///
/// # Errors
///
/// As [`assemble`].
pub fn assemble_writable(members: &[(Member, Arc<dyn BlockTarget>)]) -> Result<VolumeGroup> {
    let disks: Vec<Disk<'_>> = members
        .iter()
        .map(|(member, target)| Disk {
            member,
            source: Arc::clone(target) as Arc<dyn BlockSource>,
            target: Some(Arc::clone(target)),
        })
        .collect();
    build_group(&disks)
}

fn build_group(members: &[Disk<'_>]) -> Result<VolumeGroup> {
    let first = members
        .iter()
        .map(|disk| disk.member)
        .find(|m| !m.vg_uuid.is_empty())
        .ok_or_else(|| Error::unsupported("a volume group with no members"))?;
    if members
        .iter()
        .any(|disk| !disk.member.vg_uuid.is_empty() && disk.member.vg_uuid != first.vg_uuid)
    {
        return Err(Error::unsupported("members of different volume groups"));
    }
    let newest = members
        .iter()
        .map(|disk| disk.member)
        .filter(|m| {
            // A PV that keeps no metadata copy has no text to offer.
            m.damage.is_none() && m.vg_uuid == first.vg_uuid && !m.metadata.is_empty()
        })
        .max_by_key(|m| m.seqno);
    let Some(newest) = newest else {
        return Ok(unreadable(first, "no physical volume's metadata holds up"));
    };
    let Some(vg) = text::parse(&newest.metadata).and_then(|root| from_text(&root)) else {
        return Ok(unreadable(
            newest,
            "the group's metadata could not be understood",
        ));
    };

    let mut disks: HashMap<&str, &Disk<'_>> = HashMap::new();
    let mut stale = 0u32;
    let mut twice = false;
    for disk in members {
        if disk.member.vg_uuid != vg.id {
            continue;
        }
        if disks.contains_key(disk.member.pv_uuid.as_str()) {
            twice = true;
            continue;
        }
        if disk.member.seqno < vg.seqno {
            stale = stale.saturating_add(1);
        }
        disks.insert(disk.member.pv_uuid.as_str(), disk);
    }
    let missing: Vec<String> = vg
        .pvs
        .iter()
        .filter(|pv| !disks.contains_key(pv.id.as_str()))
        .map(|pv| pv.id.clone())
        .collect();
    let pv_count = u32::try_from(vg.pvs.len()).unwrap_or(u32::MAX);
    let missing_count = u32::try_from(missing.len()).unwrap_or(u32::MAX);
    let shared =
        vg.lock_type.is_some() || vg.status.iter().any(|s| s == "EXPORTED" || s == "SHARED");
    // Why nothing of the group may be written, if nothing may.
    let group_refusal = if names_repeat(&vg) {
        Some("the metadata names a physical volume or a volume twice")
    } else if missing_count > 0 {
        Some("a physical volume of the group is missing")
    } else if stale > 0 {
        Some("a physical volume holds older metadata than the others: run vgck on Linux first")
    } else if twice {
        Some("a physical volume of the group is there twice")
    } else if members
        .iter()
        .any(|d| d.member.damage.is_some() || d.member.damaged_copies > 0)
    {
        Some("a copy of the group's metadata is damaged: run vgck on Linux first")
    } else if members.iter().any(|d| d.member.adopted) {
        Some(
            "a physical volume of the group keeps no copy of its metadata, so nothing on it \
             shows that it still belongs here",
        )
    } else if shared {
        Some("the group is shared between hosts or marked exported")
    } else if !vg.status.iter().any(|s| s == "WRITE") {
        Some("the group is marked read-only")
    } else if uses_space_twice(&vg) {
        Some("the metadata gives the same space to two places")
    } else {
        None
    };
    let claims = Claims::of(&vg);
    let writable = !members.is_empty() && members.iter().all(|d| d.target.is_some());
    let mut builder = Builder {
        vg: &vg,
        disks: &disks,
        done: HashMap::new(),
    };
    let volumes = vg
        .lvs
        .iter()
        .filter(|lv| lv.visible && !is_pool(lv))
        .map(|lv| {
            let (source, unavailable, read_only, target) = match builder.resolve(&lv.name, 0) {
                Ok(mapped) => {
                    let read_only = group_refusal
                        .or_else(|| claims.refusal(lv))
                        .or(mapped.hazard);
                    let target = (writable && read_only.is_none())
                        .then(|| Arc::clone(&mapped) as Arc<dyn BlockTarget>);
                    let source = mapped as Arc<dyn BlockSource>;
                    (Some(source), None, read_only.map(str::to_owned), target)
                }
                Err(why) => (None, Some(why.clone()), Some(why), None),
            };
            // A snapshot goes by the name of the volume that holds its changes.
            let name = match lv.segments.first().map(|s| &s.kind) {
                Some(Kind::Snapshot { cow, .. }) => cow.clone(),
                _ => lv.name.clone(),
            };
            Volume {
                name,
                uuid: lv.id.clone(),
                len: source.as_ref().map_or_else(|| lv_len(&vg, lv), |s| s.len()),
                layout: layout_name(lv),
                source,
                unavailable,
                target,
                read_only,
            }
        })
        .collect();
    Ok(VolumeGroup {
        name: vg.name.clone(),
        uuid: vg.id.clone(),
        seqno: vg.seqno,
        extent_bytes: vg.extent_bytes,
        pvs: pv_count,
        present: pv_count.saturating_sub(missing_count),
        stale,
        missing,
        state: if missing_count == 0 {
            State::Complete
        } else {
            State::Degraded
        },
        why_unreadable: None,
        shared,
        volumes,
    })
}

fn is_pool(lv: &Lv) -> bool {
    lv.segments
        .first()
        .is_some_and(|s| matches!(s.kind, Kind::ThinPool))
}

fn lv_len(vg: &Vg, lv: &Lv) -> u64 {
    lv.segments.iter().fold(0u64, |sum, s| {
        sum.saturating_add(s.extent_count.saturating_mul(vg.extent_bytes))
    })
}

fn layout_name(lv: &Lv) -> String {
    match lv.segments.first().map(|s| &s.kind) {
        Some(Kind::Striped { stripes, .. }) if stripes.len() > 1 => "striped".to_owned(),
        Some(Kind::Striped { .. }) | None => "linear".to_owned(),
        Some(Kind::Mirror(_)) => "mirror".to_owned(),
        Some(Kind::Raid1(_)) => "RAID 1".to_owned(),
        Some(Kind::Thin) => "thin".to_owned(),
        Some(Kind::Snapshot { .. }) => "snapshot".to_owned(),
        Some(Kind::ThinPool) => "thin pool".to_owned(),
        Some(Kind::Other(other)) => other.clone(),
    }
}

/// Whether the metadata lists one physical volume (by name or by identifier) or one volume name
/// twice: its extents would then be told apart wrongly, and overlaps could go unseen.
fn names_repeat(vg: &Vg) -> bool {
    let mut pv_names = HashSet::new();
    let mut pv_ids = HashSet::new();
    let mut lv_names = HashSet::new();
    !vg.pvs
        .iter()
        .all(|pv| pv_names.insert(pv.name.as_str()) && pv_ids.insert(pv.id.as_str()))
        || !vg.lvs.iter().all(|lv| lv_names.insert(lv.name.as_str()))
}

/// Whether two places in the metadata use the same physical extents: then a write to one changes
/// the other.
fn uses_space_twice(vg: &Vg) -> bool {
    let mut used: Vec<(&str, u64, u64)> = Vec::new();
    for segment in vg.lvs.iter().flat_map(|lv| &lv.segments) {
        let Kind::Striped { stripes, .. } = &segment.kind else {
            continue;
        };
        let per_leg = u64::try_from(stripes.len())
            .ok()
            .and_then(|count| segment.extent_count.checked_div(count))
            .unwrap_or(0);
        for (pv, at) in stripes {
            used.push((pv, *at, at.saturating_add(per_leg)));
        }
    }
    used.sort_unstable();
    let mut reached: Option<(&str, u64)> = None;
    for (pv, start, end) in used {
        let max = match reached {
            Some((have, max)) if have == pv => {
                if start < max {
                    return true;
                }
                max.max(end)
            }
            _ => end,
        };
        reached = Some((pv, max));
    }
    false
}

/// The volumes that other volumes' segments name.
struct Claims<'a> {
    origins: HashSet<&'a str>,
    cows: HashSet<&'a str>,
    named: HashSet<&'a str>,
}

impl<'a> Claims<'a> {
    fn of(vg: &'a Vg) -> Self {
        let mut claims = Claims {
            origins: HashSet::new(),
            cows: HashSet::new(),
            named: HashSet::new(),
        };
        for lv in &vg.lvs {
            for segment in &lv.segments {
                if let Kind::Snapshot { origin, cow } = &segment.kind {
                    claims.origins.insert(origin);
                    claims.cows.insert(cow);
                }
                claims.named.extend(
                    segment
                        .names
                        .iter()
                        .map(String::as_str)
                        .filter(|name| *name != lv.name),
                );
            }
        }
        claims
    }

    /// Why this volume may not be written, whatever the group says.
    fn refusal(&self, lv: &Lv) -> Option<&'static str> {
        let name = lv.name.as_str();
        if self.origins.contains(name) {
            Some("it has a snapshot, which writing to it would corrupt")
        } else if self.cows.contains(name) {
            Some("it holds a snapshot's changes")
        } else if self.named.contains(name) {
            Some("another volume is built on it")
        } else if !lv.writable {
            Some("it is marked read-only")
        } else if lv.locked {
            Some("a move or change of it was interrupted: finish it with lvm on Linux")
        } else if !lv
            .segments
            .iter()
            .all(|s| matches!(s.kind, Kind::Striped { .. }))
        {
            Some("only linear and striped volumes are written")
        } else {
            None
        }
    }
}

/// Why writing `len` bytes at `offset` of this physical volume could damage more than the volume
/// that lies there, if it could.
fn leg_hazard(disk: &Disk<'_>, offset: u64, len: u64) -> Option<&'static str> {
    const METADATA: &str = "it reaches into the disk's LVM metadata";
    if offset.checked_rem(u64::from(disk.source.sector_size())) != Some(0) {
        return Some("it does not start on a sector boundary of its disk");
    }
    let Some(end) = offset.checked_add(len) else {
        return Some(METADATA);
    };
    if disk.member.data_start.is_none_or(|start| offset < start) {
        return Some(METADATA);
    }
    // The label sectors, then each metadata area the header lists.
    let areas = disk.member.areas.iter().map(|&(at, size)| {
        let end = if size == 0 {
            disk.source.len()
        } else {
            at.saturating_add(size)
        };
        (at, end)
    });
    std::iter::once((0, 4 * 512))
        .chain(areas)
        .any(|(from, to)| offset < to && from < end)
        .then_some(METADATA)
}

struct Builder<'a> {
    vg: &'a Vg,
    disks: &'a HashMap<&'a str, &'a Disk<'a>>,
    done: HashMap<String, std::result::Result<Arc<Mapped>, String>>,
}

type Built = std::result::Result<Arc<Mapped>, String>;

impl Builder<'_> {
    fn resolve(&mut self, name: &str, depth: usize) -> Built {
        if let Some(done) = self.done.get(name) {
            return done.clone();
        }
        if depth > MAX_DEPTH {
            return Err("volumes nested too deep".to_owned());
        }
        let built = self.build(name, depth);
        self.done.insert(name.to_owned(), built.clone());
        built
    }

    fn build(&mut self, name: &str, depth: usize) -> Built {
        let vg = self.vg;
        let lv = vg
            .lvs
            .iter()
            .find(|lv| lv.name == name)
            .ok_or_else(|| format!("volume {name} is not in the metadata"))?;
        let mut segs = Vec::new();
        let mut next = 0u64;
        let mut sector_size = 512u32;
        let mut hazard = None;
        for segment in &lv.segments {
            let bad = || format!("{name}: the segments do not add up");
            if segment.start_extent != next || segment.extent_count == 0 {
                return Err(bad());
            }
            next = next.checked_add(segment.extent_count).ok_or_else(bad)?;
            let start = segment
                .start_extent
                .checked_mul(vg.extent_bytes)
                .ok_or_else(bad)?;
            let len = segment
                .extent_count
                .checked_mul(vg.extent_bytes)
                .ok_or_else(bad)?;
            let map = match &segment.kind {
                Kind::Striped {
                    stripe_bytes,
                    stripes,
                } => {
                    let count = u64::try_from(stripes.len()).map_err(|_| bad())?;
                    let per_leg_extents = segment
                        .extent_count
                        .checked_div(count)
                        .filter(|n| n.checked_mul(count) == Some(segment.extent_count))
                        .ok_or_else(bad)?;
                    let per_leg = per_leg_extents
                        .checked_mul(vg.extent_bytes)
                        .ok_or_else(bad)?;
                    let mut legs = Vec::new();
                    for (pv_name, pe) in stripes {
                        let pv = vg
                            .pvs
                            .iter()
                            .find(|pv| &pv.name == pv_name)
                            .ok_or_else(|| format!("{name}: the group has no {pv_name}"))?;
                        let disk = self
                            .disks
                            .get(pv.id.as_str())
                            .ok_or_else(|| format!("{name}: a disk it uses is missing"))?;
                        if pe
                            .checked_add(per_leg_extents)
                            .is_none_or(|end| end > pv.pe_count)
                        {
                            return Err(format!("{name}: it reaches past the end of {pv_name}"));
                        }
                        let offset = pe
                            .checked_mul(vg.extent_bytes)
                            .and_then(|v| v.checked_add(pv.pe_start))
                            .ok_or_else(bad)?;
                        if offset
                            .checked_add(per_leg)
                            .is_none_or(|end| end > disk.source.len())
                        {
                            return Err(format!("{name}: it reaches past the end of its disk"));
                        }
                        sector_size = sector_size.max(disk.source.sector_size());
                        hazard = hazard.or_else(|| leg_hazard(disk, offset, per_leg));
                        // Written with the wrong start, every extent would land shifted.
                        if disk.member.data_start != Some(pv.pe_start) {
                            hazard = hazard.or(Some(
                                "the metadata and the disk disagree about where its data starts",
                            ));
                        }
                        // A stripe must sit on whole sectors, and the legs end on a whole one.
                        let sector = u64::from(disk.source.sector_size());
                        if count > 1
                            && (stripe_bytes.checked_rem(sector) != Some(0)
                                || per_leg.checked_rem(*stripe_bytes) != Some(0))
                        {
                            hazard = hazard.or(Some("its stripes do not fit its extents"));
                        }
                        legs.push(Leg {
                            source: Arc::clone(&disk.source),
                            target: disk.target.clone(),
                            offset,
                        });
                    }
                    if count == 1 {
                        Map::Linear(legs.pop().ok_or_else(bad)?)
                    } else {
                        if *stripe_bytes == 0 {
                            return Err(bad());
                        }
                        Map::Striped {
                            legs,
                            stripe: *stripe_bytes,
                        }
                    }
                }
                Kind::Mirror(images) => {
                    let pairs: Vec<(&str, u64)> =
                        images.iter().map(|(n, at)| (n.as_str(), *at)).collect();
                    self.mirror(name, &pairs, len, depth, &mut sector_size)?
                }
                Kind::Raid1(legs) => {
                    // A leg the kernel is still rebuilding holds old bytes: it is not read.
                    let mut pairs: Vec<(&str, u64)> = Vec::new();
                    for (meta, image) in legs {
                        if !self.rebuilding(meta, depth) {
                            pairs.push((image.as_str(), 0));
                        }
                    }
                    if pairs.is_empty() {
                        return Err(format!("{name}: every copy of it is still being rebuilt"));
                    }
                    self.mirror(name, &pairs, len, depth, &mut sector_size)?
                }
                Kind::ThinPool => return Err("thin pools are not read yet".to_owned()),
                Kind::Thin => return Err("thin volumes are not read yet".to_owned()),
                Kind::Snapshot { .. } => {
                    return Err("copy-on-write snapshots are not read yet".to_owned());
                }
                Kind::Other(other) => return Err(format!("the {other} layout is not read yet")),
            };
            segs.push(Seg { start, len, map });
        }
        // A segment that does not start on a sector would split a write mid-sector.
        if segs
            .iter()
            .any(|s| s.start.checked_rem(u64::from(sector_size)) != Some(0))
        {
            hazard = hazard.or(Some("its parts do not start on sector boundaries"));
        }
        let len = segs
            .last()
            .map(|s| s.start.saturating_add(s.len))
            .filter(|len| *len > 0)
            .ok_or_else(|| format!("{name}: it has no segments"))?;
        Ok(Arc::new(Mapped {
            len,
            sector_size,
            segs,
            hazard,
        }))
    }

    /// Whether the RAID metadata volume says its leg is not yet in sync: the device superblock
    /// (magic `DmRd`) holds, at byte 32, the sector up to which the leg was rebuilt, all ones when
    /// it is complete. A metadata volume that cannot be read or has no such superblock says nothing.
    fn rebuilding(&mut self, meta: &str, depth: usize) -> bool {
        let Ok(source) = self.resolve(meta, depth.saturating_add(1)) else {
            return false;
        };
        let mut head = [0u8; 40];
        if source.len() < 4096 || source.read_at(0, &mut head).is_err() {
            return false;
        }
        let (magic, rest) = head.split_at(4);
        if magic != b"DmRd" {
            return false;
        }
        rest.get(28..36)
            .and_then(|b| <[u8; 8]>::try_from(b).ok())
            .is_some_and(|b| u64::from_le_bytes(b) != u64::MAX)
    }

    /// The legs of a mirror: images that read and are long enough; the others are left out.
    fn mirror(
        &mut self,
        name: &str,
        images: &[(&str, u64)],
        len: u64,
        depth: usize,
        sector_size: &mut u32,
    ) -> std::result::Result<Map, String> {
        let mut legs = Vec::new();
        let mut why = String::new();
        for (image, extents) in images {
            let source = match self.resolve(image, depth.saturating_add(1)) {
                Ok(source) => source,
                Err(error) => {
                    why = error;
                    continue;
                }
            };
            let Some(offset) = extents.checked_mul(self.vg.extent_bytes) else {
                continue;
            };
            if offset.checked_add(len).is_none_or(|end| end > source.len()) {
                why = format!("{image} is shorter than {name}");
                continue;
            }
            *sector_size = (*sector_size).max(source.sector_size);
            legs.push(Leg {
                source,
                target: None,
                offset,
            });
        }
        if legs.is_empty() {
            return Err(format!("{name}: no copy of it can be read ({why})"));
        }
        Ok(Map::Mirror(legs))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atlas_fs_core::io::block::MemSource;

    #[test]
    fn an_extent_over_the_label_or_any_metadata_area_is_a_hazard() {
        let size = 16u64 << 20;
        let disk = MemSource::new(crate::testing::pv(
            "PVAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            &crate::testing::text(1, ["PVAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"; 2], 1, 1),
            16 << 20,
            0,
        ));
        let mut member = crate::probe(&disk).unwrap().unwrap();
        // A second area at the end of the device, as `pvcreate --pvmetadatacopies 2` leaves.
        member.areas.push((size - (1 << 20), 0));
        let held = Disk {
            member: &member,
            source: Arc::new(disk),
            target: None,
        };
        let mib = 1u64 << 20;
        assert!(leg_hazard(&held, mib, mib).is_none());
        assert!(leg_hazard(&held, size - 2 * mib, mib).is_none());
        for (offset, len) in [
            (0, 512),
            (4096, 512),
            (mib - 512, 1024),
            (size - 2 * mib, mib + 512),
            (size - 512, 512),
            (u64::MAX - 511, 1024),
            (mib + 1, 512),
        ] {
            assert!(leg_hazard(&held, offset, len).is_some(), "{offset}+{len}");
        }
    }
}
