# Changelog

## Unreleased (26.2.0-a)

- First version: PV labels, metadata areas (newest valid copy, wrapped text), the text metadata,
  linear, striped, legacy mirror and raid1 volumes.
- Write-through for linear and striped volumes (`assemble_writable`); everything else is refused
  with its reason.
- A raid1 leg whose RAID metadata volume says it is still being rebuilt is not read (the other
  legs serve the volume; none left, the volume is unavailable). Known gap: a physical volume that
  keeps no metadata copy is not matched to its group, which then shows as degraded.
- Writing refused for a group whose metadata lists a physical volume or a volume twice (two
  names reaching one disk could hide two volumes on the same extents).
