# Pluggable quality metrics

photo-bench will treat perceptual quality measurement as a pluggable metric system rather than hard-coding SSIMULACRA2 as the only meaningful quality signal. Metrics will have adapter boundaries, versioned identities, and configurable quality requirements so different use cases can select different gates.

SSIMULACRA2 and Butteraugli remain required initial metrics because the specification depends on them, but they are not architecturally privileged beyond the selected quality profile.
