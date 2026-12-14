# Hybrid encoder-settings search

photo-bench will use a hybrid encoder-settings search. Each codec adapter defines a small ordered quality ladder and fixed effort or speed defaults. Screening evaluates that ladder; validation refines only promising neighboring settings and may test slower effort levels for finalists.

The search remains explicit and reproducible: every tested parameter set is recorded in full rather than hidden inside an optimizer.
