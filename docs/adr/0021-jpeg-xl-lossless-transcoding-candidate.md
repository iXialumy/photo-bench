# JPEG XL lossless transcoding is limited to JPEG-only collections

JPEG XL lossless JPEG transcoding is eligible as a benchmark candidate only when every supported input image in the collection is JPEG. It is excluded when the collection contains PNG, WebP, AVIF, or TIFF inputs because it cannot be a global conversion configuration for those formats.

When eligible, it is represented distinctly from lossy JPEG XL recompression so exact-pixel transcoding is not confused with visually lossy compression.
