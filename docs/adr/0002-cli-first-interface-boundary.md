# CLI-first with a separated application core

photo-bench will ship first as a CLI tool. Benchmarking, conversion, reporting, configuration, and tool management will live behind an application-core boundary rather than inside CLI argument-handling code.

The initial interactive terminal interface will use `ratatui`. A GUI is explicitly deferred, but the boundary keeps it feasible later without rewriting the domain logic.

The primary workflow is positional and guided: `photo-bench <input> <output>` starts the interactive end-to-end flow. Advanced subcommands remain available for scripting, inspection, and resumption, including tool management, scanning, benchmarking, recommendation, conversion, verification, and reporting.
