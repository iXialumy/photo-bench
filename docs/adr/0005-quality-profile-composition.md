# Quality profiles support three composition models

photo-bench quality profiles will support AND-combined metric constraints, boolean expressions over metric constraints, and weighted metric scores with optional hard constraints. Presets may use simpler combinations, but the underlying model must not prevent users from composing metrics in any of these ways.

Hard constraints remain necessary because weighted scores alone can hide unacceptable quality failures in individual images.

Weighted metrics are normalized before weighting. Each weighted metric entry defines its direction and low/high anchors, which are linearly mapped to a common `0..100` scale. Raw metric values are never weighted directly across incompatible metric scales.

Quality profiles also carry fidelity requirements for codec behavior such as chroma subsampling and bit depth. A required fidelity excludes codecs or configurations that cannot satisfy it; a preferred fidelity only flags the downgrade in analysis and reports.
