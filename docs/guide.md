## Finding physical volumes

[`probe`] says whether a device, partition or image is an LVM2 physical volume. `Ok(None)` means it is not. An error means only that reading failed.

**A physical volume must never be mounted as a file system or written as one.** Treat anything `probe` returns as a member of a volume group.

```rust,no_run
use std::path::Path;

use atlas_fs_core::io::file::FileSource;

# fn main() -> Result<(), atlas_fs_core::error::Error> {
let source = FileSource::open(Path::new("disk.img"))?;
if let Some(member) = atlas_lvm::probe(&source)? {
    println!("group {:?}, PV {}", member.vg_name, member.pv_uuid);
    if let Some(why) = member.damage {
        println!("damaged: {why}");
    }
}
# Ok(())
# }
```

### What is read

- the label, in one of the first four sectors, and the PV header after it;
- every metadata area the header lists, with the text metadata unwrapped from its circular buffer;
- the checksums of the label, the area header and the text.

A PV may keep several copies of the metadata. The newest one that holds up speaks for it, so a damaged copy gives way to another.

A [`Member`] gives the group's name and identifier (empty for a PV in no group), the metadata sequence number, the device size, how many copies there are and how many are damaged, and the metadata text itself.

### A PV with no metadata of its own

`pvcreate --pvmetadatacopies 0` makes a PV that does not say which group it is in. LVM finds it through the other PVs' metadata, and [`adopt_orphans`] does the same. Call it once over every PV you found, before you group them.

```rust,no_run
use atlas_lvm::Member;

fn place(members: &mut [Member]) {
    atlas_lvm::adopt_orphans(&mut members.iter_mut().collect::<Vec<_>>());
}
```

A PV that two groups list stays out of both. A group with such a PV is read and never written.

## Volume groups

[`assemble`] takes the PVs of one group, as block sources, and builds each visible logical volume.

```rust,no_run
use std::collections::BTreeMap;
use std::sync::Arc;

use atlas_fs_core::error::Result;
use atlas_fs_core::io::block::BlockSource;

fn volume_groups(disks: Vec<Arc<dyn BlockSource>>) -> Result<()> {
    let mut found = Vec::new();
    for disk in disks {
        if let Some(member) = atlas_lvm::probe(disk.as_ref())? {
            found.push((member, disk));
        }
    }
    // A PV with no metadata copy of its own gets its group from the others.
    atlas_lvm::adopt_orphans(&mut found.iter_mut().map(|(member, _)| member).collect::<Vec<_>>());
    let mut groups = BTreeMap::new();
    for (member, disk) in found {
        // A PV may belong to no group.
        if !member.vg_uuid.is_empty() {
            groups.entry(member.vg_uuid.clone()).or_insert_with(Vec::new).push((member, disk));
        }
    }
    for members in groups.values() {
        let group = atlas_lvm::assemble(members)?;
        println!("{}: {:?}, {} of {} PVs", group.name, group.state, group.present, group.pvs);
        for volume in &group.volumes {
            match &volume.source {
                Some(source) => println!("  {} ({}): {} bytes", volume.name, volume.layout, source.len()),
                None => println!("  {}: {:?}", volume.name, volume.unavailable),
            }
        }
    }
    Ok(())
}
```

A readable volume's `source` is a [`BlockSource`](atlas_fs_core::io::block::BlockSource). Give it to the crate for its file system, such as `atlas-ext` or `atlas-xfs`.

### State of a group

| [`State`] | Meaning |
|---|---|
| `Complete` | every PV is there |
| `Degraded` | some are missing; volumes that do not need them still read |
| `Unreadable` | the metadata cannot be used; `why_unreadable` says why |

[`VolumeGroup::missing`] names the missing PVs. [`VolumeGroup::stale`] counts the PVs with older metadata than the one used. [`VolumeGroup::shared`] is set for a group shared between hosts or marked exported.

A PV seen twice, such as a disk and an image of it, counts once. `assemble` fails when there is no member of a group, or the members belong to different groups.

## Logical volume layouts

| Layout | Read | Write |
|---|---|---|
| linear | yes | yes |
| striped | yes | yes |
| mirror (the old `mirror` type) | yes, degraded too | no |
| `raid1` | yes, degraded too | no |
| thin volumes | listed, not read | no |
| copy-on-write snapshots | listed, not read | no |
| other layouts, such as `raid5`, `raid6`, `raid10` or cache | listed, not read | no |

A volume that cannot be read is still listed, with the reason in [`Volume::unavailable`]. A thin pool and the hidden parts of mirrors are not listed.

- A mirror reads from the first leg that answers.
- A `raid1` leg that the kernel was still rebuilding holds old bytes and is not read.
- The origin of a snapshot reads as it is now.

## Writing

[`assemble_writable`] takes the PVs as [`BlockTarget`](atlas_fs_core::io::block::BlockTarget)s. It gives each volume that may be written a [`Volume::target`]. **A write reaches that volume's own extents and no other byte. LVM's metadata is never changed.** You cannot create, resize or remove volumes.

**You must have the devices to yourself.** A host with the group active would not see the writes, and nothing here can tell that one does.

```rust,no_run
use std::sync::Arc;

use atlas_fs_core::error::Result;
use atlas_fs_core::io::block::BlockTarget;
use atlas_lvm::Member;

fn open_for_writing(members: &[(Member, Arc<dyn BlockTarget>)]) -> Result<()> {
    let group = atlas_lvm::assemble_writable(members)?;
    for volume in &group.volumes {
        match &volume.target {
            Some(_target) => println!("{}: writable", volume.name),
            None => println!("{}: {:?}", volume.name, volume.read_only),
        }
    }
    Ok(())
}
```

Give the target to the writer of the file system inside it, and flush it when you are done.

### When nothing in a group is written

- a PV is missing, or there twice;
- a PV holds older metadata than the others, or a damaged copy of it;
- a PV keeps no metadata copy of its own;
- the group is shared, exported or marked read-only;
- the metadata names a PV or a volume twice, or gives the same space to two places.

### When a volume is not written

- it is not made of linear and striped segments only;
- it has a snapshot, holds a snapshot's changes, or another volume is built on it;
- it is marked read-only, or a move or change of it was interrupted;
- its extents reach into LVM's own metadata, or do not sit on whole sectors;
- the metadata and the disk disagree about where its data starts.

[`Volume::read_only`] carries the reason.

## Safety and limits

- **No `unsafe`.** The crate forbids it.
- **On-disk bytes are hostile.** Every offset, size and count is checked before use. Damage is reported, never a panic.
- **Bounds.** Up to 8 MiB of metadata text, 1,024 PVs and 20,000 volumes in a group, 256 stripes, volumes nested eight deep.
- **Tested** against groups made by `lvm` 2.03, compared with what the Linux kernel read from the same images. Written volumes were checked with `vgck`, `e2fsck` and the kernel reading the files back. All of this is on image files, not physical disks.

The layouts follow the public LVM2 metadata descriptions. No LVM2 or kernel source was read.

The `test-util` feature adds the `testing` module, which builds PVs by hand for your tests.

[`CAPABILITIES`] is the same information as data.
