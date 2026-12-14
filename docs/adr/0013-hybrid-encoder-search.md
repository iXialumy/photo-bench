# Hybrid encoder-settings search

photo-bench will use a hybrid encoder-settings search. Each codec adapter defines a small ordered quality ladder and a bounded effort or speed ladder. Screening evaluates quality and effort together; validation refines only promising neighboring settings.

Behavior knobs such as bit depth, chroma subsampling, progressive mode, metadata embedding, and color-profile handling are fixed during benchmarking but remain user-overridable in configuration.

The search remains explicit and reproducible: every tested parameter set is recorded in full rather than hidden inside an optimizer.
