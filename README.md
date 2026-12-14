# photo-bench

Automated perceptual image-compression benchmarking and safe bulk conversion for a JPEG photo collection destined for Immich.

## Status

Initial repository bootstrap. The implementation specification is being aligned before implementation. Read [`docs/implementation-spec.md`](docs/implementation-spec.md) first.

## Intended shape

- Rust CLI named `photo-bench`.
- External encoder and metric executables are detected, versioned, and invoked through adapters.
- Missing external tools may be downloaded or installed by the CLI after the acquisition strategy is decided.
- Benchmark state is persistent and resumable.
- Source photographs are never modified.

## Development

Requires a current stable Rust toolchain.

```bash
cargo build
cargo test
```

## Agent setup

Matt Pocock skills and ponytail are installed as project skills under `.devin/skills/` and tracked by `skills-lock.json`. Restore them after cloning with:

```bash
npx skills@latest install
```

Repository-level agent conventions live in [`AGENTS.md`](AGENTS.md).
