# photo-bench

photo-bench benchmarks image codecs and safely converts a JPEG photo collection using one globally selected codec configuration.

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

**Quality profile**:
A named set of enabled metrics and thresholds used to accept or reject codec configurations.
_Avoid_: preset, quality setting
