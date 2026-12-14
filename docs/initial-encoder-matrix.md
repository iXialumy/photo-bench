# Initial encoder seed matrix

These are the accepted built-in sparse seeds. They are not the whole encoder search: adaptive refinement fills promising gaps after screening and validation. Every value remains user-configurable.

## Full-chroma best-fidelity view

WebP is absent because lossy WebP cannot produce full-chroma output.

| Codec | Fixed behavior | Seeds |
|---|---|---|
| JPEG XL | `--lossless_jpeg=0` | effort 7 distance 0.75 and 1.25; effort 9 distance 1.0 |
| AVIF | 10-bit, 4:4:4 | speed 4 quality 85 and 96; speed 2 quality 90 |
| MozJPEG | 4:4:4, `-sample 1x1` | quality 88, 94, 97 |

## Fidelity-matched quarter-chroma view

Bit depth does not define this view. AVIF remains 10-bit because bit depth is reported and configurable rather than a separate fidelity class.

| Codec | Matched behavior | Seeds |
|---|---|---|
| JPEG XL | `--resampling=2` approximation, explicitly flagged | effort 7 distance 0.75 and 1.25; effort 9 distance 1.0 |
| AVIF | 10-bit, 4:2:0 | speed 4 quality 85 and 96; speed 2 quality 90 |
| MozJPEG | 4:2:0, `-sample 2x2` | quality 88, 94, 97 |
| WebP | codec-inherent 8-bit 4:2:0, `-metadata all` | method 6 quality 88 and 97; method 4 quality 93 |

Total unique initial lossy configurations: 21.

## Conditional JPEG XL lossless transcode candidate

When every supported input image is JPEG, JPEG XL lossless JPEG transcoding is also eligible as a distinct source-exact candidate. It is not part of the lossy seed count and is excluded for collections containing PNG, WebP, AVIF, or TIFF inputs.

## Interpretation rules

- Encoder quality values are inputs, not comparable quality claims.
- Results are compared only through measured quality.
- Cross-codec winners inside a fidelity view are never chosen from unmatched chroma variants.
- Automatic selection may choose across fidelity classes that the profile accepts; preferred-but-not-required fidelity does not penalize smaller quarter-chroma winners.
- Approximate fidelity matches are explicitly flagged.
- When every input is already 4:2:0, irrelevant full-chroma comparison work may be skipped.
