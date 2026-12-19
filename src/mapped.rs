// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! A logical volume as a block source: a list of segments, each mapping a range of the volume onto
//! extents of physical volumes (linear, striped) or onto the same range of mirror legs. A volume
//! made of linear and striped segments alone is also a block target; a write reaches the same bytes
//! a read of that place gives, and nothing else.

use std::sync::Arc;

use atlas_fs_core::error::{Error, Result};
use atlas_fs_core::io::block::{BlockSource, BlockTarget, check_range};

/// Bytes at `offset` on `source`.
#[derive(Clone)]
pub(crate) struct Leg {
    pub(crate) source: Arc<dyn BlockSource>,
    /// The same bytes, writable, when the volume was assembled for writing.
    pub(crate) target: Option<Arc<dyn BlockTarget>>,
    pub(crate) offset: u64,
}

pub(crate) enum Map {
    Linear(Leg),
    /// Chunks of `stripe` bytes go round the legs in turn.
    Striped {
        legs: Vec<Leg>,
        stripe: u64,
    },
    /// Every leg holds the same bytes; the first that reads wins.
    Mirror(Vec<Leg>),
}

pub(crate) struct Seg {
    pub(crate) start: u64,
    pub(crate) len: u64,
    pub(crate) map: Map,
}

pub(crate) struct Mapped {
    pub(crate) len: u64,
    pub(crate) sector_size: u32,
    pub(crate) segs: Vec<Seg>,
    /// Why writing through this map would not be safe, whatever the group says.
    pub(crate) hazard: Option<&'static str>,
}

fn broken() -> Error {
    Error::unsupported("a logical volume whose map does not add up")
}

/// Where a run of a volume's bytes lies.
enum Place<'a> {
    /// At this byte of one leg.
    One(&'a Leg, u64),
    /// At this byte, past each leg's offset, of every leg.
    Mirror(&'a [Leg], u64),
}

impl Mapped {
    /// Where volume byte `pos` lies and how many of the next `max` bytes follow it in one piece.
    /// Reads and writes both go through here, so they can not disagree.
    fn place(&self, pos: u64, max: u64) -> Result<(Place<'_>, u64)> {
        let at = self
            .segs
            .partition_point(|s| s.start.saturating_add(s.len) <= pos);
        let seg = self.segs.get(at).ok_or_else(broken)?;
        let inside = pos.checked_sub(seg.start).ok_or_else(broken)?;
        let want = seg.len.checked_sub(inside).ok_or_else(broken)?.min(max);
        let (place, n) = match &seg.map {
            Map::Linear(leg) => (
                Place::One(leg, leg.offset.checked_add(inside).ok_or_else(broken)?),
                want,
            ),
            Map::Striped { legs, stripe } => {
                let count = u64::try_from(legs.len()).map_err(|_| broken())?;
                let chunk = inside.checked_div(*stripe).ok_or_else(broken)?;
                let within = inside.checked_rem(*stripe).ok_or_else(broken)?;
                let index = chunk.checked_rem(count).ok_or_else(broken)?;
                let row = chunk.checked_div(count).ok_or_else(broken)?;
                let leg = legs
                    .get(usize::try_from(index).map_err(|_| broken())?)
                    .ok_or_else(broken)?;
                let from = row
                    .checked_mul(*stripe)
                    .and_then(|v| v.checked_add(within))
                    .and_then(|v| v.checked_add(leg.offset))
                    .ok_or_else(broken)?;
                (
                    Place::One(leg, from),
                    want.min(stripe.saturating_sub(within)),
                )
            }
            Map::Mirror(legs) => (Place::Mirror(legs, inside), want),
        };
        if n == 0 {
            return Err(broken());
        }
        Ok((place, n))
    }

    /// Splits `len` bytes starting at `offset` into the pieces [`Mapped::place`] gives, each handed
    /// to `each` with its range in the buffer.
    fn pieces(
        &self,
        offset: u64,
        len: usize,
        mut each: impl FnMut(Place<'_>, std::ops::Range<usize>) -> Result<()>,
    ) -> Result<()> {
        check_range(offset, len, self.len)?;
        let mut done = 0usize;
        while done < len {
            let pos = u64::try_from(done)
                .ok()
                .and_then(|d| offset.checked_add(d))
                .ok_or_else(broken)?;
            let left = u64::try_from(len.saturating_sub(done)).map_err(|_| broken())?;
            let (place, n) = self.place(pos, left)?;
            let end = usize::try_from(n)
                .ok()
                .and_then(|n| done.checked_add(n))
                .ok_or_else(broken)?;
            each(place, done..end)?;
            done = end;
        }
        Ok(())
    }

    fn read(&self, offset: u64, buf: &mut [u8], bulk: bool) -> Result<()> {
        let read = |source: &Arc<dyn BlockSource>, from: u64, part: &mut [u8]| {
            if bulk {
                source.read_bulk(from, part)
            } else {
                source.read_at(from, part)
            }
        };
        self.pieces(offset, buf.len(), |place, range| {
            let part = buf.get_mut(range).ok_or_else(broken)?;
            match place {
                Place::One(leg, from) => read(&leg.source, from, part),
                Place::Mirror(legs, inside) => {
                    let mut last = Error::unsupported("a mirror with no legs");
                    for leg in legs {
                        let from = leg.offset.checked_add(inside).ok_or_else(broken)?;
                        match read(&leg.source, from, part) {
                            Ok(()) => return Ok(()),
                            Err(error) => last = error,
                        }
                    }
                    Err(last)
                }
            }
        })
    }

    /// Every target of every leg, each once.
    fn targets(&self) -> Vec<&Arc<dyn BlockTarget>> {
        let mut found: Vec<&Arc<dyn BlockTarget>> = Vec::new();
        for seg in &self.segs {
            let legs: &[Leg] = match &seg.map {
                Map::Linear(leg) => std::slice::from_ref(leg),
                Map::Striped { legs, .. } | Map::Mirror(legs) => legs,
            };
            for target in legs.iter().filter_map(|leg| leg.target.as_ref()) {
                if !found.iter().any(|have| Arc::ptr_eq(have, target)) {
                    found.push(target);
                }
            }
        }
        found
    }
}

impl BlockSource for Mapped {
    fn len(&self) -> u64 {
        self.len
    }

    fn sector_size(&self) -> u32 {
        self.sector_size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.read(offset, buf, false)
    }

    fn read_bulk(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.read(offset, buf, true)
    }
}

impl BlockTarget for Mapped {
    fn write_at(&self, offset: u64, buf: &[u8]) -> Result<()> {
        self.pieces(offset, buf.len(), |place, range| {
            let Place::One(leg, from) = place else {
                return Err(Error::unsupported("writing a mirrored logical volume"));
            };
            let target = leg
                .target
                .as_ref()
                .ok_or_else(|| Error::unsupported("writing a volume opened for reading"))?;
            target.write_at(from, buf.get(range).ok_or_else(broken)?)
        })
    }

    fn flush(&self) -> Result<()> {
        self.targets().into_iter().try_for_each(|t| t.flush())
    }
}
