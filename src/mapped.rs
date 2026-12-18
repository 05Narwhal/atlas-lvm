// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! A logical volume as a block source: a list of segments, each mapping a range of the volume onto
//! extents of physical volumes (linear, striped) or onto the same range of mirror legs.

use std::sync::Arc;

use atlas_fs_core::error::{Error, Result};
use atlas_fs_core::io::block::{BlockSource, check_range};

/// Bytes at `offset` on `source`.
#[derive(Clone)]
pub(crate) struct Leg {
    pub(crate) source: Arc<dyn BlockSource>,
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
}

fn broken() -> Error {
    Error::unsupported("a logical volume whose map does not add up")
}

impl Mapped {
    fn read(&self, offset: u64, buf: &mut [u8], bulk: bool) -> Result<()> {
        check_range(offset, buf.len(), self.len)?;
        let mut done = 0usize;
        while done < buf.len() {
            let pos = offset
                .checked_add(u64::try_from(done).map_err(|_| broken())?)
                .ok_or_else(broken)?;
            let at = self
                .segs
                .partition_point(|s| s.start.saturating_add(s.len) <= pos);
            let seg = self.segs.get(at).ok_or_else(broken)?;
            let inside = pos.checked_sub(seg.start).ok_or_else(broken)?;
            let left_seg = seg.len.checked_sub(inside).ok_or_else(broken)?;
            let left_buf = u64::try_from(buf.len().saturating_sub(done)).map_err(|_| broken())?;
            let want = left_seg.min(left_buf);
            let (leg, leg_at, n) = match &seg.map {
                Map::Linear(leg) => (leg, inside, want),
                Map::Striped { legs, stripe } => {
                    let count = u64::try_from(legs.len()).map_err(|_| broken())?;
                    let chunk = inside.checked_div(*stripe).ok_or_else(broken)?;
                    let within = inside.checked_rem(*stripe).ok_or_else(broken)?;
                    let index = chunk.checked_rem(count).ok_or_else(broken)?;
                    let row = chunk.checked_div(count).ok_or_else(broken)?;
                    let leg_at = row
                        .checked_mul(*stripe)
                        .and_then(|v| v.checked_add(within))
                        .ok_or_else(broken)?;
                    let leg = legs
                        .get(usize::try_from(index).map_err(|_| broken())?)
                        .ok_or_else(broken)?;
                    (leg, leg_at, want.min(stripe.saturating_sub(within)))
                }
                Map::Mirror(legs) => {
                    let n = usize::try_from(want).map_err(|_| broken())?;
                    let end = done.checked_add(n).ok_or_else(broken)?;
                    let part = buf.get_mut(done..end).ok_or_else(broken)?;
                    let mut last = Error::unsupported("a mirror with no legs");
                    let mut ok = false;
                    for leg in legs {
                        let from = leg.offset.checked_add(inside).ok_or_else(broken)?;
                        let result = if bulk {
                            leg.source.read_bulk(from, part)
                        } else {
                            leg.source.read_at(from, part)
                        };
                        match result {
                            Ok(()) => {
                                ok = true;
                                break;
                            }
                            Err(error) => last = error,
                        }
                    }
                    if !ok {
                        return Err(last);
                    }
                    done = end;
                    continue;
                }
            };
            let n_usize = usize::try_from(n).map_err(|_| broken())?;
            if n_usize == 0 {
                return Err(broken());
            }
            let end = done.checked_add(n_usize).ok_or_else(broken)?;
            let part = buf.get_mut(done..end).ok_or_else(broken)?;
            let from = leg.offset.checked_add(leg_at).ok_or_else(broken)?;
            if bulk {
                leg.source.read_bulk(from, part)?;
            } else {
                leg.source.read_at(from, part)?;
            }
            done = end;
        }
        Ok(())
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
