# CLI-first with a separated application core

photo-bench will ship first as a CLI tool. Benchmarking, conversion, reporting, configuration, and tool management will live behind an application-core boundary rather than inside CLI argument-handling code.

The initial interactive terminal interface will use `ratatui`. A GUI is explicitly deferred, but the boundary keeps it feasible later without rewriting the domain logic.
