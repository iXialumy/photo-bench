# Codec selection modes and allowlist

photo-bench will support interactive and automatic codec selection. Both modes operate only over a codec allowlist supplied by the user or the default allowlist. The default allowlist is JPEG XL, AVIF, WebP, and JPEG/MozJPEG.

Interactive selection presents codec and setting trade-offs so the user can make the final informed choice. Interactive selection is the default because it should require less typing. Automatic selection requires an explicit flag and chooses the codec and settings that satisfy the selected quality profile at the minimum size for the benchmarked image set. If no candidate satisfies the profile, selection fails explicitly rather than weakening the requirements.
