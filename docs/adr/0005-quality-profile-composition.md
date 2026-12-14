# Quality profiles support three composition models

photo-bench quality profiles will support AND-combined metric constraints, boolean expressions over metric constraints, and weighted metric scores with optional hard constraints. Presets may use simpler combinations, but the underlying model must not prevent users from composing metrics in any of these ways.

Hard constraints remain necessary because weighted scores alone can hide unacceptable quality failures in individual images.
