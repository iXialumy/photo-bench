# Codec-declared parameter schemas

Codec adapters will declare typed parameter schemas instead of exposing free-form key/value encoder settings or hard-coding per-codec structs throughout the benchmark engine. A schema defines each parameter's type, valid range or variants, command-line mapping, role, and whether users may override it.

Runtime encoder settings are validated against the schema and stored as canonical key/value data. This keeps benchmark, recommendation, caching, and conversion logic codec-independent while preserving adapter-level validation.
