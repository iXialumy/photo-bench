# Metadata loss policy

photo-bench will never silently lose metadata. Conversion may continue when metadata cannot be represented losslessly, but every loss or transformation must be classified in per-file warnings, the conversion manifest, and the final verification report. `--strict-metadata` turns those warnings into conversion failures.

Required metadata is orientation, ICC color profile, and EXIF metadata. GPS remains included as EXIF metadata by default, with an explicit removal option. XMP is optional best-effort metadata rather than a hard requirement. photo-bench restores representable missing metadata after encoding when necessary and then verifies the result.

Orientation and color-profile failures are always hard failures because they change how pixels are interpreted rather than merely losing auxiliary metadata. Other required-metadata loss is a visible warning by default and a failure with `--strict-metadata`. XMP loss is reported but does not fail conversion unless a user-defined profile makes it required.
