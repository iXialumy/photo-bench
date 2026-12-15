# Interactive quality profile editor

photo-bench provides an interactive `ratatui` editor for creating and editing KDL quality profiles under `~/.config/photo-bench/profiles/`. This fulfills the structured profile editor deferred in ADR-0011.

Entry points:
- `photo-bench profile edit [name]` opens the editor for `<name>` (pre-populated from the built-in `default` profile when `<name>` does not yet exist), or opens a profile picker when `[name]` is omitted. Invoking `profile edit` without an interactive TTY fails with an explicit error.
- `photo-bench profile delete <name>` removes a saved profile file.
- In the guided workflow (`photo-bench <input> <output>`), when neither `--auto` nor `--profile` is passed, photo-bench prompts to pick an existing profile (defaulting to `default_profile`), edit it, or create a new one before benchmarking.

Editor behavior:
- Covers all five sections of a quality profile: metric constraints, boolean gate expression, weighted quality score entries, fidelity requirements, and per-file size-reduction policy.
- Boolean gate editing defaults to an auto-synced AND of all constraints and can be toggled to a free-text custom expression validated live with `BoolExprParser`.
- Saving emits canonical KDL validated through `QualityProfile::parse` before writing atomically; hand-written comments or custom formatting in existing files are not preserved.
- `default.kdl` may be edited directly, with in-editor Save As and Reset-to-default actions.
- Invalid edits block saving with an inline validation message, and exiting with unsaved changes requires confirmation.
