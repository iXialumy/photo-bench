# photo-bench

photo-bench benchmarks image codecs and safely converts a supported image collection using one globally selected codec configuration.

## Language

**Application core**:
The interface-independent part of photo-bench that owns benchmarking, conversion, reporting, configuration, and tool management.
_Avoid_: business logic, backend

**Tool cache**:
A user-local directory where photo-bench stores externally acquired encoder, decoder, metadata, and metric executables.
_Avoid_: vendor directory, tool installation

**Managed tool**:
An external executable acquired and versioned by photo-bench in the **Tool cache**.
_Avoid_: bundled dependency

**System tool**:
An external executable already installed through the operating system or manually by the user.
_Avoid_: native tool, global tool

**Metric adapter**:
The boundary that runs one quality metric, normalizes its output, and records the metric version for reproducibility.
_Avoid_: metric wrapper, scorer

**Codec adapter**:
The boundary that encodes, decodes, validates capabilities, and records versioned settings for one image codec.
_Avoid_: codec wrapper, encoder plugin

**Input adapter**:
The boundary that detects and decodes one accepted input image format into the normalized comparison representation.
_Avoid_: file loader, importer

**Codec allowlist**:
The codecs eligible for benchmarking or selection in one run.
_Avoid_: enabled codecs, supported codecs

**Interactive selection**:
The mode where photo-bench presents benchmark trade-offs and the user chooses the final codec configuration.
_Avoid_: manual mode, TUI mode

**Automatic selection**:
The mode where photo-bench chooses the minimum-size codec configuration satisfying the selected **Quality profile**.
_Avoid_: non-interactive mode, best codec mode

**Feature-stratified sample**:
A deterministic image sample selected to cover measurable visual and metadata characteristics rather than semantic scene labels.
_Avoid_: representative sample, random sample

**Quality profile**:
A named set of metric constraints, boolean composition, and optional weighted scoring used to accept, reject, or rank codec configurations.
_Avoid_: preset, quality setting

**Metric constraint**:
A comparison between one metric statistic and a configured threshold inside a **Quality profile**.
_Avoid_: gate, rule

**Fidelity requirement**:
A required or preferred codec behavior inside a **Quality profile**, such as chroma subsampling or bit depth.
_Avoid_: quality behavior, format setting

**Fidelity-matched comparison**:
A benchmark view where codecs are compared only through variants with equivalent fidelity behavior.
_Avoid_: fair comparison, normalized comparison

**Quality score**:
A weighted numeric score derived from enabled metrics inside a **Quality profile**.
_Avoid_: weighted average

**Canonical comparison image**:
An orientation-applied lossless PNG with correct color-profile interpretation used as the input to metric evaluation.
_Avoid_: normalized image, metric input

**Boundary candidate**:
A codec configuration near the quality-profile acceptance boundary that is selected for validation or refinement.
_Avoid_: finalist, candidate setting

**Original-copy fallback**:
A conversion result where the original file is copied unchanged because the converted output did not satisfy the configured per-file size-reduction policy.
_Avoid_: skipped conversion, passthrough

**Fidelity class**:
A codec output behavior category, such as full chroma, quarter chroma, or source-exact, used for fidelity-matched comparison.
_Avoid_: chroma behavior class, subsampling mode, color format
