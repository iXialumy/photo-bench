# Pluggable codec adapters

photo-bench will treat codecs as pluggable adapters rather than hard-coding the original three-codec benchmark matrix throughout the application. The initial adapter set is JPEG XL, AVIF, WebP, and JPEG.

External plugin discovery is deferred, but the adapter boundary should keep a future plugin system feasible without redesigning benchmarking, recommendation, conversion, or verification.
