# Initial encoder seed matrix

These are the accepted built-in sparse seeds. They are not the whole encoder search: adaptive refinement fills promising gaps after screening. Every value remains user-configurable.

## Best-fidelity view

| Codec | Fixed behavior | Seeds |
|---|---|---|
| JPEG XL | `--lossless_jpeg=0` | effort 7 distance 0.75 and 1.25; effort 9 distance 1.0 |
| AVIF | 10-bit, 4:4:4 | speed 4 quality 85 and 96; speed 2 quality 90 |
| MozJPEG | 4:4:4, `-sample 1x1` | quality 88, 94, 97 |
| WebP | codec-inherent 8-bit 4:2:0, `-metadata all` | method 6 quality 88 and 97; method 4 quality 93 |

## Fidelity-matched quarter-chroma view

| Codec | Matched behavior | Additional seeds |
|---|---|---|
| JPEG XL | `--resampling=2` approximation, explicitly flagged | effort 7 distance 0.75 and 1.25; effort 9 distance 1.0 |
| AVIF | 8-bit, 4:2:0 | speed 4 quality 85 and 96; speed 2 quality 90 |
| MozJPEG | 4:2:0, `-sample 2x2` | quality 88, 94, 97 |
| WebP | already in this fidelity class | reuse the best-fidelity results |

Total unique initial configurations: 21.

## Interpretation rules

- Encoder quality values are inputs, not comparable quality claims.
- Results are compared only through measured quality.
- Best-fidelity and fidelity-matched views are never mixed when selecting a winner.
- Approximate fidelity matches are explicitly flagged.
