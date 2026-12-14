# Tool version drift refuses conversion by default

Conversion refuses to use an encoder or metric tool version different from the version recorded for the selected benchmark configuration. Benchmark evidence is version-specific, so silent drift would weaken reproducibility.

An explicit `--allow-tool-version-drift` override may downgrade the refusal to a visible warning. The override does not update the benchmark evidence; it only records that the user accepted the drift.
