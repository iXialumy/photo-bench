# Persistent tool management with user-controlled acquisition

photo-bench will keep persistent configuration for external tools, show which required tools are missing or unsuitable, and let the user choose between installing them manually through the operating system or having photo-bench acquire them into a user-local tool cache.

Local tools are detected first. Managed downloads use pinned versions and checksums where available; MozJPEG may require a pinned source build because the project does not publish official Linux binaries. Acquisition happens only after explicit user confirmation.
