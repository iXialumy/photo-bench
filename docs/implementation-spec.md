# Implementation Specification: photo-bench

> Historical alignment input. This document is preserved as the original specification, but the ADRs in `docs/adr/` supersede it wherever they differ, including implementation language, codec set, profile format, sampling, fidelity rules, and tie-breaking behavior.

**Project:** Automated perceptual image compression benchmark and bulk converter  
**Target platform:** Linux  
**Primary language:** Python 3.12+  
**Target use case:** Optimize a professional photographer's JPEG collection before importing it into Immich.

## 1. Project objective

Build a robust, reproducible CLI utility that benchmarks modern image codecs against an existing collection of high-quality JPEG photographs.

The utility must identify the best codec and global encoder settings that achieve substantial storage savings while maintaining very high perceptual image quality.

The supported codecs are:

1. JPEG XL (JXL), using `cjxl`.
2. AVIF, using `avifenc`.
3. JPEG, using MozJPEG (`cjpeg`).

The utility must evaluate image quality automatically. The user operates the tool on a headless Linux server and cannot manually inspect generated images.

The resulting optimized collection will subsequently be imported into Immich.

### Fundamental design decision

Use one codec and one global set of encoding parameters for the entire collection.

Do NOT optimize quality individually for each image.

Different images will naturally produce different file sizes, but the encoding configuration must remain consistent.

## 2. Functional overview

The application must support five operations:

1. Sample a collection.
2. Benchmark codecs and quality settings.
3. Analyze benchmark results and recommend a configuration.
4. Convert the complete collection.
5. Verify the resulting collection.

Expected workflow:

```text
Original JPEG collection
        |
        v
Representative sample selection
        |
        v
Benchmark JXL, AVIF and MozJPEG
        |
        v
Perceptual quality evaluation
        |
        v
Aggregate results
        |
        v
Select one codec and global settings
        |
        v
Convert entire collection
        |
        v
Verify output and metadata
        |
        v
Immich import directory
```

## 3. Technology stack

### Python

Use Python 3.12 or newer.

Recommended libraries:

- Typer: CLI interface.
- Pydantic: configuration and data validation.
- Pillow: image inspection and metadata handling.
- NumPy: numerical operations where required.
- Rich: terminal output and progress reporting.
- SQLite: persistent benchmark database.
- Jinja2: HTML report generation.
- pytest: automated tests.

Keep external encoder execution separate from Python image-processing code.

Use `subprocess.run()` with argument lists, never shell command concatenation.

### External tools

Required:

| Tool | Purpose |
|---|---|
| cjxl | JPEG XL encoding |
| djxl | JPEG XL decoding |
| avifenc | AVIF encoding |
| avifdec | AVIF decoding |
| cjpeg | MozJPEG encoding |
| SSIMULACRA 2 | Perceptual quality measurement |
| Butteraugli | Additional perceptual comparison |
| ExifTool | Metadata inspection and verification |

Use official project distributions where possible.

Projects:

- https://github.com/libjxl/libjxl
- https://github.com/AOMediaCodec/libavif
- https://github.com/mozilla/mozjpeg
- https://github.com/cloudinary/ssimulacra2
- https://github.com/google/butteraugli
- https://exiftool.org/

The application must detect tool availability and versions during startup.

Do not assume that command-line interfaces are identical across versions. Implement encoder and metric adapters, validate executable capabilities, and test the actual installed versions.

## 4. CLI interface

The application should be named `photo-bench`.

Proposed commands:

```bash
photo-bench doctor

photo-bench sample ./photos \
    --count 100 \
    --output ./benchmark/sample

photo-bench benchmark ./photos \
    --sample ./benchmark/sample \
    --output ./benchmark

photo-bench report ./benchmark

photo-bench recommend ./benchmark \
    --target-ssimulacra2 95

photo-bench convert ./photos \
    --benchmark ./benchmark \
    --output ./immich-import

photo-bench verify ./immich-import \
    --source ./photos
```

Additional commands:

```bash
photo-bench list-benchmarks
photo-bench show-config
photo-bench version
```

All commands should provide useful help output.

Support:

- Configurable worker count.
- Configurable temporary directory.
- Configurable output directory.
- Resume after interruption.
- Verbose and quiet modes.
- Dry-run mode for conversion.
- JSON output where appropriate.

## 5. Sampling strategy

Benchmarking the entire collection with every codec and quality setting is unnecessarily expensive.

Implement representative sampling.

Default sample size: 100 images.

Allow the user to increase it to 200 or more.

The sample must be deterministic and reproducible.

Use a fixed random seed, configurable by the user.

### Stratification

Avoid selecting only random photographs.

Try to represent different photographic characteristics:

- Portraits.
- Landscapes.
- Indoor photographs.
- Night photographs.
- High-detail scenes.
- Images with significant sensor noise or grain.
- Smooth gradients and skies.
- Images with shadows and dark areas.
- Images with foliage and fine textures.

Use inexpensive image statistics and metadata to help create diverse samples.

Do not assume that EXIF metadata is always available.

Record which images were selected and why.

If automatic classification is not reliable, use deterministic sampling across image dimensions, file sizes and visual statistics.

## 6. Benchmark configuration

### Initial benchmark matrix

Use the following initial settings.

| Codec | Quality settings |
|---|---|
| JPEG XL | Distance 0.5, 0.75, 1.0 |
| AVIF | Quality 90, 93, 96 |
| MozJPEG | Quality 90, 93, 96 |

For JPEG XL:

- Use lossy encoding.
- Explicitly disable lossless JPEG transcoding.
- Use effort 7 initially.
- Optionally test effort 9 for finalists.

Example:

```bash
cjxl input.jpg output.jxl \
    --lossless_jpeg=0 \
    --distance=0.75 \
    --effort=7
```

For AVIF:

- Use 10-bit encoding where supported and appropriate.
- Test a fixed encoding speed.
- Start with speed 4.
- Keep color and chroma settings consistent across benchmark variants.
- Record all actual encoder parameters.

Example:

```bash
avifenc input.jpg output.avif \
    --qcolor 93 \
    --speed 4
```

Check the actual installed `avifenc` version for the exact accepted arguments.

For MozJPEG:

- Use progressive JPEG.
- Use optimized Huffman coding.
- Preserve the original color profile.
- Use the selected quality setting.

Example:

```bash
cjpeg -quality 93 \
    -optimize \
    -progressive \
    -outfile output.jpg \
    input.ppm
```

Use a suitable conversion pipeline when the encoder requires a different input format.

### Important

The quality scales of JXL, AVIF and JPEG are not comparable.

Never assume JXL distance 1.0 equals AVIF quality 90 or JPEG quality 90.

The comparison must be based on measured output quality.

## 7. Perceptual quality evaluation

This is the most important component of the project.

### Primary metric: SSIMULACRA 2

Use SSIMULACRA 2 as the primary perceptual metric.

Reference:

https://github.com/cloudinary/ssimulacra2

Calculate the score for every original/encoded image pair.

Record:

- Score.
- Image identifier.
- Codec.
- Quality setting.
- Encoded file size.
- Encoding time.

Do not rely only on the average.

For each codec/configuration calculate:

- Mean score.
- Median score.
- 1st percentile.
- 5th percentile.
- 10th percentile.
- Minimum score.
- Number of images below each configured threshold.

### Secondary metric: Butteraugli

Use Butteraugli as an additional perceptual quality metric.

Reference:

https://github.com/google/butteraugli

Record the resulting distance for every image.

Lower is better.

Use Butteraugli as a secondary validation and ranking criterion, not as a metric directly interchangeable with SSIMULACRA 2.

### Proposed initial quality thresholds

These are configurable experimental thresholds, not universal perceptual guarantees.

| Metric | Initial target |
|---|---:|
| Average SSIMULACRA 2 | >= 95 |
| 5th percentile SSIMULACRA 2 | >= 92 |
| Extreme outliers | Investigate |
| Butteraugli | Record distribution and validate |

The application must not silently recommend a configuration that meets the average target but has substantial quality failures in individual images.

If no configuration satisfies the thresholds, report that explicitly.

Never silently lower the quality requirements.

### Comparison consistency

This is critical.

All encoded variants must be decoded to a consistent comparison representation before evaluating quality.

Requirements:

- Same pixel dimensions as the source.
- Correct orientation.
- Consistent color management.
- Consistent bit depth where possible.
- Consistent color space.
- Correct ICC profile interpretation.
- No resizing during quality evaluation.
- No additional sharpening or denoising.

The original JPEG must be treated as the reference.

The objective is to measure additional degradation introduced by conversion, not the quality of the original photographer's export.

Investigate the exact input/output color requirements of both metrics before implementing their adapters.

## 8. Camera grain and texture preservation

Photographic grain must not be mistaken for irrelevant noise.

The photographer's original texture should be preserved.

Include additional diagnostic measurements where practical:

- High-frequency energy preservation.
- Edge/detail preservation.
- Texture-region quality statistics.
- Quality distribution for high-noise images.

These metrics should be diagnostic safeguards, not replacements for the primary perceptual metrics.

Do not automatically denoise photographs.

Do not apply sharpening.

Do not apply resizing.

The application should be conservative when encoding dark, noisy photographs and fine textures.

## 9. Two-stage benchmarking

To minimize CPU consumption, implement two stages.

### Stage 1: Initial screening

Use approximately 30 representative photographs.

Run the complete initial benchmark matrix.

Discard codec/configuration candidates that are clearly inferior.

### Stage 2: Validation

Take the two best codec candidates and evaluate them against another 100–200 representative photographs.

Test the most promising quality settings.

If two settings are close, prefer the higher-quality setting unless the storage savings are substantial.

The final recommendation must be based on the validation dataset, not just the initial screening dataset.

Allow the user to disable staged benchmarking and run the complete matrix directly.

## 10. Codec recommendation algorithm

The recommendation algorithm should:

1. Exclude configurations that fail the minimum quality requirements.
2. Compare average and lower-percentile quality.
3. Compare total and average file sizes.
4. Compare encoding time.
5. Consider the worst-performing images.
6. Rank the remaining configurations by storage efficiency.

Primary optimization objective:

Find the smallest average file size that satisfies all configured perceptual quality requirements.

Do not use a weighted average alone to hide poor image quality.

If multiple candidates are effectively equivalent, report the trade-offs instead of inventing a definitive winner.

Include a recommendation for each codec, even when that codec does not win overall.

## 11. Global encoder configuration

The application must select one global encoder configuration.

Example:

```yaml
codec: jxl

settings:
  distance: 0.75
  effort: 7

quality_requirements:
  ssimulacra2_mean: 95
  ssimulacra2_p05: 92
```

This configuration must apply to every image.

Per-image quality adaptation is explicitly out of scope.

The application may still record individual image sizes and quality scores.

## 12. Conversion

Example:

```bash
photo-bench convert ./photos \
    --benchmark ./benchmark \
    --output ./immich-import
```

Requirements:

- Preserve directory structure.
- Preserve filenames where possible.
- Change file extensions according to the selected codec.
- Never overwrite source files.
- Never modify source files.
- Preserve timestamps where practical.
- Preserve EXIF metadata.
- Preserve ICC color profiles.
- Preserve orientation.
- Preserve relevant copyright and camera metadata.
- Preserve GPS information by default, with an option to remove it.
- Produce a conversion manifest.

Use ExifTool where necessary for metadata verification and copying.

Do not assume that copying metadata blindly is always correct. Validate metadata handling for each codec.

If metadata is stored in sidecar files, preserve and associate those files appropriately.

### Failure handling

If an image fails to convert:

- Log the error.
- Keep the original unchanged.
- Mark the image as failed.
- Continue processing other images unless the user requested fail-fast behavior.

Do not silently substitute another codec.

## 13. Conversion verification

After conversion, verify:

- Every input image has a corresponding output.
- All output files can be decoded.
- Dimensions match.
- Orientation is correct.
- ICC profiles are preserved where applicable.
- Required metadata is preserved.
- File sizes are recorded.
- No unexpected files are present.
- No source files have been modified.

Generate a final conversion report.

## 14. Output structure

Suggested output:

```text
benchmark/
    config.yaml
    database.sqlite

    sample/
        selected-files.txt

    variants/
        jxl/
        avif/
        mozjpeg/

    reports/
        benchmark.csv
        summary.json
        report.html
        recommendations.json

immich-import/
    photos/
        ...

    manifest.json
    conversion-report.json
```

Avoid keeping all temporary variants indefinitely.

Provide an option to delete benchmark artifacts after successful evaluation.

## 15. HTML report

The HTML report is important because the utility runs on a headless server.

It must be usable from a browser on another computer.

No external JavaScript CDN or internet connection should be required.

Include:

### Overview

- Number of tested photographs.
- Number of benchmark variants.
- Benchmark duration.
- Original total storage.
- Recommended codec.
- Recommended global settings.
- Projected storage savings.

### Codec comparison

Show:

- Mean SSIMULACRA 2.
- Median SSIMULACRA 2.
- 5th percentile.
- Minimum score.
- Mean Butteraugli distance.
- Average file size.
- Total file size.
- Encoding speed.

### Quality distribution

Include charts:

- SSIMULACRA 2 distribution.
- Butteraugli distribution.
- File-size distribution.
- Quality versus file size.
- Per-codec comparison.

### Outliers

List the worst-performing photographs for each codec/configuration.

Include filenames, quality scores, file sizes and relevant image characteristics.

Since the user cannot inspect images visually, this section must make quality problems easy to identify through numerical analysis.

## 16. Performance and reliability

Requirements:

- Configurable parallel worker count.
- Respect available CPU resources.
- Avoid excessive memory usage.
- Use temporary files safely.
- Clean up abandoned temporary files.
- Resume interrupted benchmarks.
- Cache results.
- Avoid repeating completed encodings.
- Log tool versions and command parameters.
- Support large collections.
- Provide progress reporting.

Use a SQLite database to track completed tasks.

Every benchmark result should have a reproducible identity based on:

- Source file hash.
- Encoder name and version.
- Encoder parameters.
- Metric version.
- Relevant comparison settings.

A changed source file or encoder configuration must invalidate the corresponding cached result.

## 17. Immich compatibility considerations

The target is an Immich import directory.

JPEG XL and AVIF are both candidates, but successful server-side ingestion does not guarantee that every Immich client can display the original format.

The implementation must not assume that Android Gallery, the Immich Android app, or other applications support JXL.

Do not modify Immich's internal storage.

Generate a standalone directory suitable for normal Immich import.

Before full conversion, document any client compatibility limitations identified during testing.

The user should be able to choose JPEG as a fallback if compatibility becomes more important than compression.

## 18. Testing requirements

Write automated tests covering:

- CLI argument validation.
- Tool detection.
- Encoder adapter execution.
- Quality metric adapter execution.
- Benchmark result caching.
- Interrupted benchmark recovery.
- Metadata preservation.
- ICC profile preservation.
- Orientation handling.
- Conversion failure handling.
- Output manifest generation.
- Recommendation algorithm.
- Source immutability.
- Duplicate filenames.
- Nested directory structures.
- Unicode filenames.
- Unsupported files.
- Corrupt input files.

Include a small set of synthetic test images and, where possible, public-domain photographic test images.

Do not commit private user photographs.

## 19. Acceptance criteria

The implementation is complete when:

1. `photo-bench doctor` correctly detects all required tools and versions.
2. A sample can be generated deterministically.
3. All three codecs can be benchmarked.
4. At least two perceptual metrics can be evaluated.
5. Results are stored persistently.
6. Interrupted benchmarks can resume.
7. HTML and CSV reports are generated.
8. The recommendation algorithm respects quality constraints.
9. One global codec/configuration can be selected.
10. The entire collection can be converted without modifying originals.
11. Metadata and color profiles are verified.
12. The output is suitable for Immich import.
13. Automated tests pass.
14. Documentation includes installation and usage instructions.

## 20. Explicit non-goals

Do not implement:

- Per-image codec selection.
- Per-image quality optimization.
- Automatic denoising.
- Automatic sharpening.
- Automatic resizing.
- RAW development.
- Face recognition.
- Immich API integration.
- Automatic upload to Immich.
- Destructive modification of originals.

Keep the application focused on compression benchmarking and safe bulk conversion.

## 21. Implementation priorities

Recommended development order:

**Milestone 1 – Foundation**
- Project structure.
- CLI.
- Tool detection.
- Encoder adapters.
- Basic conversion.

**Milestone 2 – Benchmarking**
- Sampling.
- Encoding matrix.
- Decoding.
- SSIMULACRA 2.
- Butteraugli.
- SQLite storage.

**Milestone 3 – Analysis**
- Statistical aggregation.
- Recommendation algorithm.
- CSV and HTML reports.

**Milestone 4 – Production conversion**
- Global configuration.
- Parallel processing.
- Resume support.
- Metadata verification.
- Conversion manifests.

**Milestone 5 – Hardening**
- Comprehensive tests.
- Documentation.
- Large collection testing.
- Performance tuning.

## 22. Instructions to the implementing agent

Before implementation:

1. Inspect the current versions and exact CLI interfaces of all external tools.
2. Verify the availability and command-line interface of SSIMULACRA 2 and Butteraugli.
3. Verify color-management requirements and supported input/output formats.
4. Identify any metadata limitations of AVIF and JXL.
5. Write a short architecture proposal before implementing the complete utility.

Do not invent command-line options based on examples from outdated versions.

Do not assume that metric scores are directly comparable across different tools.

Use small integration fixtures to validate actual encoder/decoder behavior.

Prioritize reproducibility, correctness and source-file safety over implementation speed.

**Final product goal:** A reliable Linux CLI utility that determines which single image codec and global encoding configuration provide the best storage reduction for a professional JPEG photo collection while preserving perceptual quality, then converts the complete collection safely for Immich.
