# XDG paths and TOML configuration

photo-bench will use XDG-compatible locations by default: `~/.config/photo-bench/config.toml` for persistent configuration and quality profiles, `~/.cache/photo-bench/tools` for managed tools, and user-selected output directories for benchmark data.

TOML is the configuration format because it is explicit, diff-friendly, and well supported in Rust without inventing a profile registry before one is needed.
