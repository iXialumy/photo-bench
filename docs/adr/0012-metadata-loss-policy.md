# Metadata loss policy

photo-bench will never silently lose metadata. Conversion may continue when metadata cannot be represented losslessly, but every loss or transformation must be classified in per-file warnings, the conversion manifest, and the final verification report. `--strict-metadata` turns those warnings into conversion failures.

Orientation and color-profile failures are always hard failures because they change how pixels are interpreted rather than merely losing auxiliary metadata.
