// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Putting the physical volumes of one group together and building each logical volume.

use std::collections::HashMap;
use std::sync::Arc;

use atlas_fs_core::error::{Error, Result};
use atlas_fs_core::io::block::BlockSource;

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

/// Assembles the group `members` belong to. They must all carry the same group identifier; a
/// physical volume seen twice (a disk and an image of it) counts once.
pub fn assemble(members: &[(Member, Arc<dyn BlockSource>)]) -> Result<VolumeGroup> {
    let first = members
        .iter()
        .map(|(member, _)| member)
        .find(|m| !m.vg_uuid.is_empty())
        .ok_or_else(|| Error::unsupported("a volume group with no members"))?;
    if members
        .iter()
        .any(|(member, _)| !member.vg_uuid.is_empty() && member.vg_uuid != first.vg_uuid)
    {
        return Err(Error::unsupported("members of different volume groups"));
    }
    let newest = members
        .iter()
        .map(|(member, _)| member)
        .filter(|m| m.damage.is_none() && m.vg_uuid == first.vg_uuid)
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

    let mut sources: HashMap<&str, &Arc<dyn BlockSource>> = HashMap::new();
    let mut stale = 0u32;
    let mut seen: Vec<&str> = Vec::new();
    for (member, source) in members {
        if member.vg_uuid != vg.id || seen.contains(&member.pv_uuid.as_str()) {
            continue;
        }
        seen.push(&member.pv_uuid);
        if member.seqno < vg.seqno {
            stale = stale.saturating_add(1);
        }
        sources.entry(member.pv_uuid.as_str()).or_insert(source);
    }
    let missing: Vec<String> = vg
        .pvs
        .iter()
        .filter(|pv| !sources.contains_key(pv.id.as_str()))
        .map(|pv| pv.id.clone())
        .collect();
    let pv_count = u32::try_from(vg.pvs.len()).unwrap_or(u32::MAX);
    let missing_count = u32::try_from(missing.len()).unwrap_or(u32::MAX);
    let mut builder = Builder {
        vg: &vg,
        sources: &sources,
        done: HashMap::new(),
    };
    let volumes = vg
        .lvs
        .iter()
        .filter(|lv| lv.visible && !is_pool(lv))
        .map(|lv| {
            let (source, unavailable) = match builder.resolve(&lv.name, 0) {
                Ok(source) => (Some(source), None),
                Err(why) => (None, Some(why)),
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
        shared: vg.lock_type.is_some()
            || vg.status.iter().any(|s| s == "EXPORTED" || s == "SHARED"),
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

struct Builder<'a> {
    vg: &'a Vg,
    sources: &'a HashMap<&'a str, &'a Arc<dyn BlockSource>>,
    done: HashMap<String, std::result::Result<Arc<dyn BlockSource>, String>>,
}

type Built = std::result::Result<Arc<dyn BlockSource>, String>;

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
                        let source = self
                            .sources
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
                            .is_none_or(|end| end > source.len())
                        {
                            return Err(format!("{name}: it reaches past the end of its disk"));
                        }
                        sector_size = source.sector_size();
                        legs.push(Leg {
                            source: Arc::clone(source),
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
                Kind::Raid1(images) => {
                    let pairs: Vec<(&str, u64)> = images.iter().map(|n| (n.as_str(), 0)).collect();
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
        let len = segs
            .last()
            .map(|s| s.start.saturating_add(s.len))
            .filter(|len| *len > 0)
            .ok_or_else(|| format!("{name}: it has no segments"))?;
        Ok(Arc::new(Mapped {
            len,
            sector_size,
            segs,
        }))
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
            *sector_size = source.sector_size();
            legs.push(Leg { source, offset });
        }
        if legs.is_empty() {
            return Err(format!("{name}: no copy of it can be read ({why})"));
        }
        Ok(Map::Mirror(legs))
    }
}
