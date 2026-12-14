# Unsupported files are skipped unless copying is requested

Conversion skips files outside the supported image input set by default and lists them in the conversion report. This includes unsupported image formats, videos, RAW files, and unrelated sidecar files.

An explicit user option may copy unsupported files unchanged into the output tree. Copied files are classified as unprocessed copies rather than conversions. Source files are never modified.

XMP sidecars associated with supported image inputs are an exception: they are copied and reassociated with the converted output by default so ratings, keywords, copyright, and editing metadata remain connected after the image extension changes.
