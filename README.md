# photo-bench

`photo-bench` benchmarks image codecs on a photo collection, chooses one global codec/configuration, converts the collection without modifying sources, verifies metadata and dimensions, and writes an Immich-ready output tree.

The implementation is a Rust CLI. Interactive and automatic modes share the same core library so a GUI can be added later without owning benchmark or conversion logic.

## Install and tools

Requires a current stable Rust toolchain. Build locally with:

```bash
cargo build --release
```

Inspect external tools and install missing managed copies into `~/.cache/photo-bench/tools` with:

```bash
photo-bench tools status
photo-bench tools install
```

Managed installation downloads official JXL, AVIF, WebP, and ExifTool distributions. MozJPEG is built from a pinned source snapshot and therefore requires `cmake` on the system unless `cjpeg` and `djpeg` are already installed.

Initialize persistent configuration with:

```bash
photo-bench config init
```

Configuration lives under `~/.config/photo-bench/`; quality profiles are KDL files in `~/.config/photo-bench/profiles/`.

## Guided workflow

Interactive by default:

```bash
photo-bench ./photos ./immich-import
```

Automatic winner selection:

```bash
photo-bench --auto ./photos ./immich-import
```

Restrict acceptable codecs:

```bash
photo-bench --codecs jxl,avif ./photos ./immich-import
```

Useful conversion policy flags:

```bash
photo-bench --copy-unsupported ./photos ./immich-import
photo-bench --strict-metadata ./photos ./immich-import
photo-bench --remove-gps ./photos ./immich-import
```

The guided workflow scans input, benchmarks candidates, lets you choose a validated candidate interactively (or chooses the smallest passing candidate with `--auto`), converts the collection, and writes JSON, CSV, and standalone HTML reports to `<output>/photo-bench-report/`.

## Advanced commands

```bash
photo-bench scan ./photos
photo-bench benchmark ./photos ./photos.bench --codecs jxl,avif,webp,mozjpeg
photo-bench convert ./photos ./immich-import --benchmark ./photos.bench
photo-bench profile list
photo-bench profile default
photo-bench profile edit [name]
photo-bench profile delete <name>
```

A benchmark workdir is resumable. Conversion also keeps per-file state in the output directory, so an interrupted conversion can be rerun safely.

## Behavior summary

- Inputs: JPEG, PNG, WebP, AVIF, and TIFF. Animated images, multi-page TIFFs, floating-point decoded inputs, and CMYK inputs are classified as unsupported rather than silently flattened.
- PNG `cICP`, `gAMA`, and `cHRM` color metadata is color-managed into canonical sRGB pixels before benchmarking or conversion when no higher-precedence ICC or sRGB metadata is present.
- Codec adapters: JPEG XL, AVIF, WebP, and MozJPEG.
- Metrics: SSIMULACRA2 and Butteraugli.
- Collections of 50 or fewer supported images are benchmarked exhaustively; larger collections use deterministic screening and validation samples.
- Chroma fidelity is compared in separate `full-chroma` and `quarter-chroma` views; approximations are flagged.
- Automatic selection chooses the smallest passing validated candidate, with encoding time breaking near-ties.
- A configurable per-file size-reduction policy can copy the original when conversion does not save enough space. The default is 5%.
- XMP sidecars are copied and reassociated by default. Other unsupported files are skipped and reported unless `--copy-unsupported` is used.
- Output stem collisions are detected before conversion and fail with a collision list.
- Conversion refuses encoder version drift from the benchmark unless `--allow-tool-version-drift` is passed.
- Sources are never modified.

## Development

```bash
cargo fmt
cargo test
```

The original specification is preserved in [`docs/implementation-spec.md`](docs/implementation-spec.md), but current behavior is defined by the implementation and ADRs under [`docs/adr/`](docs/adr/). Repository-level agent conventions live in [`AGENTS.md`](AGENTS.md).

## Agent setup

Matt Pocock skills and ponytail are installed as project skills under `.devin/skills/` and tracked by `skills-lock.json`. Restore them after cloning with:

```bash
npx skills@latest install
```
