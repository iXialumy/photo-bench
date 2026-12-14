# KDL quality profile files

Quality profiles will live as separate KDL files, one per profile, under `~/.config/photo-bench/profiles/`. KDL is compact and human-editable for named constraints, boolean gates, normalization, and weighted scoring while avoiding a custom parser.

This refines the earlier configuration decision: TOML remains the main application configuration format, but quality profiles are not embedded in that TOML file. A structured profile editor is deferred until after the core CLI workflow works.
