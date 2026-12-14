# Encoders read source files directly when supported

Codec adapters use source files as encoder input when the encoder supports that input format correctly. They fall back to a normalized lossless intermediate when direct input is unsupported or unreliable.

Metric comparison still uses the canonical orientation-applied PNG representation from ADR-0016. Metadata copying and restoration are handled independently from pixel encoding. Adapter documentation and benchmark metadata must record whether direct or intermediate input was used because the choice can affect compression behavior.
