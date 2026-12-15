# Canonical comparison representation

photo-bench will decode source references and encoded variants into an orientation-applied lossless PNG comparison representation before metric evaluation. The comparison image must carry the correct ICC profile, with profiles reattached when a decoder omits them, and use 16-bit PNG when the decoded image is above 8-bit depth.

PNG inputs without a higher-precedence ICC or sRGB chunk are color-managed before comparison when they carry non-sRGB cICP, gAMA, or non-sRGB cHRM chunks. Their pixels are transformed from the PNG cICP color space, gamma, or primary chromaticities into sRGB and represented as 16-bit images, so encoder input filtering and metric evaluation compare the intended colors rather than uninterpreted sample values. PNGs using these chunks are not passed directly to encoders even when the encoder supports PNG input.

This normalization prevents decoder differences in orientation, PNG color metadata, and ICC handling from being measured as compression quality. The metric tools remain responsible for their documented internal conversion to linear sRGB.
