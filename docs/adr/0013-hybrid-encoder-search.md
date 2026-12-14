# Hybrid encoder-settings search

photo-bench will use a hybrid encoder-settings search. Each codec adapter defines sparse quality and effort seeds rather than a dense initial grid. Screening evaluates quality and effort together; adaptive refinement fills promising gaps instead of relying on a large fixed matrix. Validation refines only promising neighboring settings.

Behavior knobs such as bit depth, chroma subsampling, progressive mode, metadata embedding, and color-profile handling are fixed during benchmarking but remain user-overridable in configuration.

The search remains explicit and reproducible: every tested parameter set is recorded in full rather than hidden inside an optimizer.
