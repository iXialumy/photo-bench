# Initial default quality profile

The initial default quality profile hard-gates both perceptual metrics:

- mean SSIMULACRA2 across the validation sample must be at least 95
- fifth-percentile SSIMULACRA2 across the validation sample must be at least 92
- every sampled image must have Butteraugli max-norm at most 1.0

High-fidelity codec behavior, such as full chroma and higher bit depth where applicable, is preferred but not required. Required fidelity behavior remains available through user-defined profiles.

The default profile does not need weighted scoring. Weighted scoring remains part of the quality-profile foundation for user-defined profiles.
