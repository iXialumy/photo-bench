# Output filename collisions fail before conversion

photo-bench detects output filename collisions during conversion preflight and fails before writing any conversion output. The error lists all colliding source paths and their conflicting output path.

The tool does not silently rename colliding outputs. Users can rename inputs or narrow conversion scope before retrying.
