# Canonical comparison representation

photo-bench will decode source references and encoded variants into an orientation-applied lossless PNG comparison representation before metric evaluation. The comparison image must carry the correct ICC profile, with profiles reattached when a decoder omits them, and use 16-bit PNG when the decoded image is above 8-bit depth.

This normalization prevents decoder differences in orientation and metadata handling from being measured as compression quality. The metric tools remain responsible for their documented internal conversion to linear sRGB.
