# Use Rust-only implementation

The original implementation specification proposed Python 3.12, but the user explicitly chose Rust as the implementation language. photo-bench will be implemented entirely in Rust unless integration testing proves that a required external component cannot be driven correctly from Rust.

This replaces the proposed Python stack with Rust-native crates and keeps external image codecs and metric tools as separate executables. The specification remains the source for behavior, while this decision overrides its Python-specific technology recommendations.
