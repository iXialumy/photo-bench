# Hybrid encoder-settings search

photo-bench will use a hybrid encoder-settings search. Each codec adapter defines a small ordered quality ladder and a bounded effort or speed ladder. Screening evaluates quality and effort together; validation refines only promising neighboring settings.

The search remains explicit and reproducible: every tested parameter set is recorded in full rather than hidden inside an optimizer.
