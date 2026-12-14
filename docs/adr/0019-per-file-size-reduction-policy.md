# Per-file minimum size-reduction policy

Quality profiles may define a minimum per-file output size reduction as a relative percentage or absolute byte count. The default is a 5% relative reduction.

When a converted output does not satisfy the configured reduction, photo-bench copies the original file unchanged into the output tree and reports that file as an explicit original-copy fallback. The fallback is visible in the manifest and report rather than treated as a successful codec conversion.

The fallback policy is ignored during codec selection. Benchmarking and recommendation use raw encoder output size and quality so conversion policy cannot change which codec wins. Reports may show fallback rates as additional conversion information.
