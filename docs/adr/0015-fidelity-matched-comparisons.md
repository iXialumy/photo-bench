# Fidelity-matched codec comparisons

photo-bench will keep best-fidelity and fidelity-matched benchmark views separate. When one codec cannot satisfy a preferred fidelity, codecs that can satisfy it must also provide matching downgraded variants where possible, so cross-codec comparisons remain fair.

The recommender must not mix unmatched fidelity variants when declaring a codec winner. Best-fidelity results may still be reported separately so users can see the cost or benefit of the fidelity requirement itself.

Fidelity matching uses behavior classes rather than claims of exact implementation equivalence. When a codec cannot implement a class literally, it uses its closest supported behavior and the report explicitly flags the approximation.

Initially, chroma behavior is the only fidelity dimension that creates separate comparison views. Bit depth is recorded, configurable, and flagged in reports, but it does not create additional comparison views.

Chroma classes are absolute output behavior classes rather than source-relative classes. Source chroma is detected and reported. When every input image is already 4:2:0, irrelevant full-chroma comparison work may be skipped because full-chroma output cannot restore absent source chroma detail.
