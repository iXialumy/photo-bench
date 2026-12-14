# Hybrid encoder-settings search

photo-bench will use a hybrid encoder-settings search. Each codec adapter defines sparse quality and effort seeds rather than a dense initial grid. Screening evaluates quality and effort together; adaptive refinement fills promising gaps instead of relying on a large fixed matrix. Validation refines only promising neighboring settings.

Adaptive refinement uses a bracketing-and-budget stopping rule. For each codec and fidelity view, it attempts to find passing and failing configurations around the acceptance boundary, then refines toward the smallest passing size. It stops when the boundary is sufficiently bracketed, no useful untested neighbor remains, or the configured refinement budget is exhausted. The default refinement budget is 12 additional configurations across all codecs and fidelity views, allocated adaptively rather than evenly. Refinement chooses the next primary quality setting through deterministic quality-guided interpolation inside the current bracket, using the binding constraint or score margin when one is meaningful. It falls back to midpoint bisection when no meaningful margin exists or observations are non-monotonic. Refinement does not use a random or black-box optimizer.

Selection is size-first once a configuration satisfies the quality profile. Encoding time is a tie-breaker or near-tie-breaker rather than part of the primary objective. Candidates within 1% average output size are near-ties, so the faster candidate wins among them. Interactive mode shows the size-versus-time Pareto frontier so the user can choose a faster configuration manually.

Validation uses the best boundary candidate for each codec in each acceptable chroma-fidelity view. If a codec has no passing candidate after screening and refinement, its closest failing boundary candidate is still validated so reports can show how close it came. If a boundary candidate fails validation, photo-bench steps upward in quality and continues bounded refinement using the validation set. If the refinement budget is exhausted or no higher-quality setting exists, that codec and fidelity view are reported as failed. Final selection is based on validation results rather than screening results alone.

Behavior knobs such as bit depth, chroma subsampling, progressive mode, metadata embedding, and color-profile handling are fixed during benchmarking but remain user-overridable in configuration.

The search remains explicit and reproducible: every tested parameter set is recorded in full rather than hidden inside an optimizer.
