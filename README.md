# atlas-lvm

LVM2 (the volume groups `lvm` makes), in safe Rust, on any
[`atlas-fs-core`](https://github.com/05Narwhal/atlas-fs-core) block source: a whole disk, a
partition, or an image of either. It reads volume groups and writes through linear and striped
volumes; it never changes LVM's own metadata.

- `probe` finds a physical volume's label and reads the newest valid copy of the group's
  metadata from its metadata areas (checksums checked, the circular buffer unwrapped). A PV must
  never be mounted as a filesystem: treat anything `probe` returns as a member.
- `assemble` puts the PVs of one group together, names the missing ones, and builds each visible
  logical volume as a block source: linear, striped, legacy mirror and raid1 (degraded too).
  A physical volume with no metadata copy of its own is found through the others' metadata
  (`adopt_orphans`); such a group is read and not written.
  Thin volumes and copy-on-write snapshots are listed and reported as not read yet, as are
  other layouts such as raid5; a thin pool itself is not listed.
- `assemble_writable` does the same over block targets and gives each linear or striped volume a
  target, when the group is complete, every physical volume is there once with the same current
  and undamaged metadata, and nothing else is built on the volume (a snapshot origin is refused).
  A write reaches the volume's own extents and no other byte. The reason is given where there is
  no target. The caller must have the devices to itself: a host with the group active would not
  see the writes.

The layouts follow the public LVM2 metadata descriptions and were checked against volume groups
made by `lvm` 2.03 and the kernel's own `dmsetup table`. No LVM2 or kernel source was read.
Written volumes were checked by `vgck`, `e2fsck` and the kernel reading the same files back.

## Quick start

Give it every disk you have, as `atlas-fs-core` block sources.

```rust,no_run
use std::collections::BTreeMap;
use std::sync::Arc;

use atlas_fs_core::io::block::BlockSource;

fn volume_groups(disks: Vec<Arc<dyn BlockSource>>) -> atlas_fs_core::error::Result<()> {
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
        for volume in &group.volumes {
            println!("{}/{}: {} bytes", group.name, volume.name, volume.len);
        }
    }
    Ok(())
}
```

## Capabilities

<!-- capabilities:lvm2 -->
**LVM2** (layer)

| Feature | Read | Write |
|---|---|---|
| Read data | generated images (`test:lvm_volumes_match_what_lvm_says`): linear, striped, legacy mirror and raid1 volumes, degraded mirrors too, a raid1 leg still being rebuilt skipped; thin pools and snapshots are listed, not read | - |
| Multi-device | generated images (`test:lvm_volumes_match_what_lvm_says`): groups across several physical volumes; a missing one is named | - |
| Check | generated images (`test:a_damaged_metadata_copy_gives_way_to_the_other`): label, area header and text checksums; the newest valid copy; extents checked against the disk | - |
| Overwrite | - | generated images (`test:random_writes_land_where_the_model_says_and_nowhere_else`): linear and striped volumes of a complete, current group, into the volume's own extents; mirrors, snapshots and their origins stay read only, as does a group whose metadata names a disk or volume twice, or with a PV that keeps no metadata copy; LVM's metadata is never changed |
<!-- /capabilities:lvm2 -->

## Licence

MIT OR Apache-2.0, at your option.
