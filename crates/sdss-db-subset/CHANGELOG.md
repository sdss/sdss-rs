# Changelog

## 0.1.1 - 2026-12-20

### 🚀 New

- `key` can also be a string with the columns separated by commas (e.g. `key: catalogid, source_id`), in addition to a list.

### ✨ Improved

- Rows not inserted because they conflict with a unique constraint of the destination table (for example its primary key), although they are not in it by key, are counted and reported with a warning, instead of being skipped silently.

## 0.1.0 - 2026-12-20

### 🚀 New

- Initial version: copies from a source to a destination database the rows of large catalogue tables associated with a set of targets, skipping rows that the destination already has.
- YAML configuration of the tables, each subset in `all`, `catalogid` (by the catalogids of `targetdb.target` or another target table) or `join` mode (by the rows that join with the subset of another table).
- The configuration is read from standard input if `CONFIG` is `-`.
- `where` in `all` mode to copy only the rows of the table that match an SQL condition, for example the rows added since the last copy.
- `--generate-config` to write a configuration from the catalogue tables of the source database, including the `version`, `sdss_id_flat` and `sdss_id_to_catalog` tables in `all` mode.
- Checks of the configuration against both databases before copying: column names and types must match, and every statement is tried with `EXPLAIN` or in a rolled-back transaction.
- Rows are streamed with binary (or `--text`) `COPY` into a temporary table and inserted with an anti-join on the key, in chunks of catalogids (`--chunk-size`), each committed in its own transaction.
- Nested loops are disabled for the insert of chunks of more than 100,000 rows, so that the existing rows are found with a hash anti-join instead of one index lookup per row.
- `--create-tables` to create the tables missing on the destination, with their primary key and indexes.
- Autovacuum is disabled on the destination tables during the copy and always restored, also on Ctrl-C. `--vacuum` runs `VACUUM (FREEZE, ANALYZE)` after the copy.
- `--work-mem` for the insert on the destination and `--source-workers` for parallel queries on the source.
- `--progress` to record the chunks copied and skip them in later runs without querying the source.
- `--skip` to leave tables of the configuration uncopied while keeping the subset of the tables that join with them.
- `--dry-run` to run the checks and print the SQL without copying, and `--debug` to log the SQL, the catalogid range of each chunk and the time of each step.
