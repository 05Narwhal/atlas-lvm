# atlas-lvm

LVM2 (the volume groups `lvm` makes), in safe Rust, on any
[`atlas-fs-core`](https://github.com/05Narwhal/atlas-fs-core) block source: a whole disk, a
partition, or an image of either. **Read only for now.**

- `probe` finds a physical volume's label and reads the newest valid copy of the group's
  metadata from its metadata areas (checksums checked, the circular buffer unwrapped). A PV must
  never be mounted as a filesystem: treat anything `probe` returns as a member.
- `assemble` puts the PVs of one group together, names the missing ones, and builds each visible
  logical volume as a block source: linear, striped, legacy mirror and raid1 (degraded too).
  Thin pools and copy-on-write snapshots are listed and reported as not read yet.

The layouts follow the public LVM2 metadata descriptions and were checked against volume groups
made by `lvm` 2.03 and the kernel's own `dmsetup table`. No LVM2 or kernel source was read.

## Capabilities

<!-- capabilities:lvm2 -->
**LVM2** (layer)

| Feature | Read | Write |
|---|---|---|
| Read data | generated images (`test:lvm_volumes_match_what_lvm_says`): linear, striped, legacy mirror and raid1 volumes, degraded mirrors too; thin pools and snapshots are listed, not read | - |
| Multi-device | generated images (`test:lvm_volumes_match_what_lvm_says`): groups across several physical volumes; a missing one is named | - |
| Check | generated images (`test:a_damaged_metadata_copy_gives_way_to_the_other`): label, area header and text checksums; the newest valid copy; extents checked against the disk | - |
| Overwrite | - | not supported |
<!-- /capabilities:lvm2 -->

## Licence

MIT OR Apache-2.0, at your option.
