# Changelog

## Unreleased (26.2.0-a)

- First version: PV labels, metadata areas (newest valid copy, wrapped text), the text metadata,
  linear, striped, legacy mirror and raid1 volumes.
- Write-through for linear and striped volumes (`assemble_writable`); everything else is refused
  with its reason.
