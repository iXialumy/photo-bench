# Codec selection modes and allowlist

photo-bench will support interactive and automatic codec selection. Both modes operate only over a codec allowlist supplied by the user or the default allowlist.

Interactive selection presents codec and setting trade-offs so the user can make the final informed choice. Automatic selection chooses the codec and settings that satisfy the selected quality profile at the minimum size for the benchmarked image set. If no candidate satisfies the profile, selection fails explicitly rather than weakening the requirements.
