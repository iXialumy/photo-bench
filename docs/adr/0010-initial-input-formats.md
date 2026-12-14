# Initial input formats

The first implementation will accept JPEG, PNG, WebP, AVIF, and TIFF input images. HEIC and RAW input are out of initial scope; RAW development remains an explicit non-goal, and HEIC can be considered later through an input adapter.

Every accepted input format requires normalized decoding, orientation handling, color-management validation, and metadata-preservation tests rather than being treated as merely another file extension.
