# Initial input formats

The first implementation will accept JPEG, PNG, WebP, AVIF, and TIFF input images. HEIC and RAW input are out of initial scope; RAW development remains an explicit non-goal, and HEIC can be considered later through an input adapter.

Every accepted input format requires normalized decoding, orientation handling, color-management validation, and metadata-preservation tests rather than being treated as merely another file extension.

Accepted input formats are both benchmarkable and convertible. The decoded source image is the quality reference even when that source format was already lossy; the objective is to measure additional degradation introduced by conversion.
