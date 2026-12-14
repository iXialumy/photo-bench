# Feature-stratified sampling

Initial sampling will be deterministic and feature-stratified using measurable visual statistics, image dimensions, file size, and available metadata. photo-bench will record the measurable characteristics responsible for each selection.

Semantic labels such as portrait, landscape, indoor, and foliage will not be claimed unless a future semantic classifier can support them. Machine-learning-based classification is explicitly deferred behind a possible later adapter.

Collections with 50 or fewer supported images are benchmarked exhaustively by default because the objective is to optimize conversion of that exact set. In that case the whole collection acts as both the screening and validation set. Larger collections use a default deterministic sample of 100 distinct images split into 30 screening images and 70 validation images. The exhaustive threshold and sample sizes remain configurable.
