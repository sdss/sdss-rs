# sdss-db-subset

Copies from a source to a destination database the rows of large catalogue tables that are associated with a set of targets (by default, those in `targetdb.target`), skipping rows that the destination already has.

## Installation

```console
cargo install --git https://github.com/sdss/sdss-rs sdss-db-subset
```

This installs the `sdss-db-subset` binary in `~/.cargo/bin`. See the [main README](../../README.md#installing-the-command-line-tools) for how to install a specific version or to a different location.

## Usage

```console
sdss-db-subset config.yaml --source postgresql://sdss_user@operations.sdss.org/sdss6db \
                           --destination postgresql://sdss_user@pipelines.sdss.org/sdss6db
sdss-db-subset config.yaml -s ... -d ... --dry-run   # check and print the SQL (first chunk) only
sdss-db-subset --generate-config config.yaml -s ...  # write a configuration from the source tables
```

| Option | Environment variable | Default |
| --- | --- | --- |
| `CONFIG` (positional: the configuration file; `-` for standard input) | | required |
| `-s`, `--source` (URI of the database rows are read from) | `SDSS_DB_SUBSET_SOURCE` | required |
| `-d`, `--destination` (URI of the database rows are inserted into) | `SDSS_DB_SUBSET_DESTINATION` | required |
| `--generate-config FILE` (write a configuration and exit; `-` for standard output) | | |
| `--catalog-schema` (schema of the catalogue tables, for `--generate-config`) | | `catalogdb` |
| `--create-tables` (create tables missing on the destination) | | off |
| `--vacuum` (`VACUUM (FREEZE, ANALYZE)` each table after the copy) | | off |
| `-c`, `--chunk-size` (catalogids per chunk; `0` for none) | `SDSS_DB_SUBSET_CHUNK_SIZE` | `1000000` |
| `--text` (use text instead of binary `COPY`) | | off |
| `--work-mem` (for the insert on the destination) | `SDSS_DB_SUBSET_WORK_MEM` | server default |
| `--source-workers` (parallel workers per query on the source; see [Performance](#performance)) | `SDSS_DB_SUBSET_SOURCE_WORKERS` | server default |
| `--progress FILE` (record the chunks copied and skip them in later runs; see [Resuming](#resuming)) | `SDSS_DB_SUBSET_PROGRESS` | none |
| `--skip TABLE` (tables of the configuration not to copy; repeat or separate with commas; see [Resuming](#resuming)) | | none |
| `-n`, `--dry-run` | | off |
| `--connect-timeout` (s) | `SDSS_DB_SUBSET_CONNECT_TIMEOUT` | `10` |
| `--debug` (also logs the SQL, the catalogid range of each chunk and the time of each step; `-v` and `--verbose` are aliases) | | off |

URIs use the libpq format. Passwords not in the URI are read from `~/.pgpass` (or `$PGPASSFILE`).

## Configuration

The configuration is a YAML file with the list of tables to copy, in order. [`config.example.yaml`](config.example.yaml) has the large `catalogdb` tables used by targetdb. With `-` as `CONFIG`, it is read from standard input, for example to pass a short configuration from the command line:

```console
sdss-db-subset - -s ... -d ... <<'EOF'
tables:
  - table: catalogdb.version
    mode: all
EOF
```

```yaml
tables:
  - table: catalogdb.catalog_to_gaia_dr3_source
    mode: catalogid
  - table: catalogdb.gaia_dr3_source
    mode: join
    join: catalogdb.catalog_to_gaia_dr3_source
  - table: catalogdb.gaia_dr3_xp_params
    mode: join
    join: catalogdb.catalog_to_gaia_dr3_source
    left: source_id
    right: source_id
    key: [source_id]
```

Table names must include the schema. Each table has one of three modes:

- `all`: all the rows of the table, except those that already exist on the destination. Use it for tables that are needed whole, like small lookup tables. The rows are copied in a single chunk, in one transaction, whatever `--chunk-size` is. `where` optionally limits the copy to the rows that match an SQL condition, which is inserted as is in the query on the source and can use the columns of the table without qualifying them. For example, to copy only the rows added to a large table since the last copy, given the highest primary key on the destination:

  ```yaml
  - table: catalogdb.sdss_id_flat
    mode: all
    where: pk > 123456789
  ```

  The rows that don't match are neither read nor sent, but only if the condition can use an index of the table on the source. A table that joins with an `all` table with `where` uses only the rows that match.

- `catalogid`: rows whose `catalogid` is in the `target` table (`targetdb.target` by default, or the `target` key of the table, e.g. `target: sandbox.new_targets`). Both tables must have a `catalogid` column. The target table is only read on the source.
- `join`: rows whose `left` column matches the `right` column of a row in the subset of the `join` table. The `join` table must be defined earlier in the file, and its own subset is used. For example, `gaia_dr3_source` above is subset by the rows of `catalog_to_gaia_dr3_source` whose `catalogid` is in `targetdb.target`. Joins can be chained, and a table can join with an `all` table (then it is copied in a single chunk too). If only one of `left` and `right` is given, the other has the same name. If neither is given, the join table must be the `catalog_to_<table>` table of the table, and the primary key of the table is used for both.

`key` optionally gives the columns used to skip rows that already exist on the destination, as a list (`key: [catalogid, source_id]`) or as a string with the columns separated by commas (`key: catalogid, source_id`). By default the primary key is used (on the destination, else on the source), or for `catalog_to_<name>` tables without one, `catalogid` and the column named like the primary key of `<name>` (e.g. `catalogid, source_id`). Tables without a primary key, like `gaia_dr3_xp_params`, need a `key`.

### Generating a configuration

`--generate-config FILE` writes a configuration with the tables of the source (only `--source` is needed) and exits, without copying anything. An existing file is not overwritten. It includes:

- The `version`, `sdss_id_flat` and `sdss_id_to_catalog` tables of the catalogue schema, if they exist, in `all` mode.
- `catalog` and every `catalog_to_<name>` table of the catalogue schema (`--catalog-schema`, `catalogdb` by default), in `catalogid` mode. A `catalog_to_<name>` table without a primary key gets `key: [catalogid, target_id]` if it has a `target_id` column and the default key can't be used.
- Every `<name>` table that has a `catalog_to_<name>` table, in `join` mode with it. The primary key of `<name>` is matched with the column of the same name in `catalog_to_<name>` (the default, so `left` and `right` are omitted), or else with its `target_id` column.

Tables that can't be configured automatically (for example, a `<name>` table without a single-column primary key) are written commented out, with the reason. Review the file before using it: remove the tables that don't need to be copied, and add the ones to copy whole with `mode: all`.

## How it works

### Checks

Before anything is changed, the configuration is checked against both databases, and all the problems found are reported together:

- Each table exists on the source and on the destination (or, with `--create-tables`, can be created there). The column names and types must be the same on both databases; the column order, indexes and primary keys may differ.
- The columns of the subset exist: none in `all` mode, `catalogid` for the table and target table in `catalogid` mode, and the `left` and `right` columns in `join` mode. The key columns exist.
- On the destination, the table is an ordinary table owned by the user (needed to change its autovacuum setting and to vacuum it).
- Every statement of the copy is tried without changing anything: the select on the source with `EXPLAIN`, and on the destination, in a transaction that is rolled back, the creation of the table (with `--create-tables`), the temporary table and the insert with `EXPLAIN`. This catches problems like missing privileges, schemas, types or extensions.

### Copy

The catalogids of each target table are split into chunks of `--chunk-size` distinct catalogids (the first and last chunks are open-ended). Tables in `all` mode, and the tables that join with them, are copied in a single chunk. Each table is copied one chunk at a time, and for each chunk, in its own transaction on the destination:

1. The subset is streamed with `COPY (SELECT ...) TO STDOUT` on the source into `COPY ... FROM STDIN` on the destination, into a temporary table (`ON COMMIT DROP`).
2. The temporary table is analysed and its rows are inserted into the final table with `WHERE NOT EXISTS` on the key and `ON CONFLICT DO NOTHING`. If the chunk has more than 100,000 rows, nested loops are disabled for the insert (`SET LOCAL enable_nestloop = off`), so that the existing rows are found with a hash anti-join instead of one index lookup per row. Smaller chunks, like those of incremental updates or of `all` tables filtered with `where`, keep the plan chosen by PostgreSQL, usually the index lookups. The queries on the source are not affected.

   Rows that are not in the final table by key but conflict with one of its unique constraints, usually the primary key, are not inserted either. This happens when the key doesn't identify the rows in the same way on both databases, for example when the destination already has some rows of the source with a different primary key. Such rows are counted as conflicting in the log, with a warning, and the chunk is committed without them. Using the primary key as the key avoids this, if the destination has no rows with a primary key that's on the source for a different row.

The catalogid range is applied both to the target table and to the `catalogid` column it is matched with, so the indexes on that column can be used. In `join` mode, the join tables are joined to the table (`FROM table JOIN join ON ...`) rather than matched with `IN`, so that the rows of the table are looked up by the parallel workers of the query; with `IN`, PostgreSQL looks them up in a single process. A row that matches several rows of the join tables is then streamed once for each, and only one row for each key is inserted (`SELECT DISTINCT ON (key)`). In `catalogid` mode, if `catalogid` is part of the key, the range is also applied when looking up the existing rows, so the insert reads only the rows of the final table in the range (through an index on `catalogid`) instead of the whole table.

If a chunk fails, nothing is changed for that chunk, but earlier chunks stay committed; rerunning skips their rows when inserting (they are still streamed again, unless `--progress` is used; see [Resuming](#resuming)). The remaining chunks of that table are skipped, the other tables are still copied, and the command exits with an error at the end.

The progress is logged as `[i/N] table` for the i-th of the N tables: one line per chunk with the rows copied, how many were new, and the size and time of the chunk, a line every minute while a chunk is streamed, and a summary when the table is done. With `--debug`, the catalogid range of each chunk, the time of the copy and of the insert, and the SQL statements are logged too. Log messages go to standard error, so standard output only has the SQL of `--dry-run` and the configuration of `--generate-config -`.

### Resuming

With `--progress FILE`, a line is appended to `FILE` (created if it doesn't exist) for each chunk committed on the destination, with the table, the catalogid range of the chunk, and the rows copied and inserted. Later runs with the same file skip the chunks listed in it without reading anything from the source, and the tables whose chunks are all listed. A run that was stopped or failed can then be resumed by running the same command again.

A chunk is skipped only if its table and catalogid range are exactly the same as in the file. The ranges are recomputed in each run, so if `--chunk-size` changes, they no longer match and all the chunks are copied again (safely, since existing rows are not inserted twice). If catalogids are added to the target table, the chunks from the first one that contains them onward usually change and are copied again, but the last chunk, which is open-ended, keeps its range if it doesn't grow beyond `--chunk-size`, and is skipped even if it has new catalogids. Don't reuse a progress file after the target table changes; to copy the rows of new targets, see [Incremental updates](#incremental-updates). The file doesn't record the configuration of the tables: after changing the subset of a table, remove its lines from the file (or use a new file). If a run stops between the commit of a chunk and the writing of its line, the chunk is copied again in the next run.

To resume a run that didn't use `--progress`, list the tables already copied with `--skip` (e.g. `--skip catalogdb.catalog,catalogdb.catalog_to_allwise`). Skipped tables are still checked and can be joined with, so they don't need to be removed from the configuration (which would break the tables that join with them), but they are otherwise left untouched on the destination: they are not copied, vacuumed or indexed, and their autovacuum setting is not changed.

### Incremental updates

To bring a destination up to date after a small number of catalogids have been added to the target table, copy only the rows of the new catalogids: list them in a table on the source (a delta table) and use it as the `target` of the `catalogid` tables. Rerunning the full configuration would also work (existing rows are not inserted twice), but it reads the rows of all the targets on the source again, which is where most of the time goes, and `--progress` doesn't help (see [Resuming](#resuming)).

1. Keep a table on the source, in a schema you can write to, with the catalogids already copied. Create it once, after the initial copy finishes without errors. If the configuration includes `catalogdb.catalog`, its catalogids on the destination are those copied:

   ```console
   psql $SOURCE -c "CREATE TABLE sandbox.subset_synced (catalogid bigint PRIMARY KEY)"
   psql $DESTINATION -c "\copy (SELECT catalogid FROM catalogdb.catalog) TO 'synced.csv'"
   psql $SOURCE -c "\copy sandbox.subset_synced FROM 'synced.csv'"
   ```

2. Before each update, create the delta table with the catalogids of the target table not copied yet. The primary key and `ANALYZE` let the planner use the indexes on `catalogid`:

   ```sql
   DROP TABLE IF EXISTS sandbox.subset_delta;
   CREATE TABLE sandbox.subset_delta AS
       SELECT DISTINCT catalogid FROM targetdb.target WHERE catalogid IS NOT NULL
       EXCEPT SELECT catalogid FROM sandbox.subset_synced;
   ALTER TABLE sandbox.subset_delta ADD PRIMARY KEY (catalogid);
   ANALYZE sandbox.subset_delta;
   ```

3. Use a copy of the configuration in which every table in `catalogid` mode has `target: sandbox.subset_delta`. The tables in `join` mode don't change, since they use the subset of their join table:

   ```yaml
   tables:
     - table: catalogdb.catalog_to_gaia_dr3_source
       mode: catalogid
       target: sandbox.subset_delta
     - table: catalogdb.gaia_dr3_source
       mode: join
       join: catalogdb.catalog_to_gaia_dr3_source
   ```

4. Run the copy with the new configuration and, if it finishes without errors, add the delta to the catalogids copied:

   ```sql
   INSERT INTO sandbox.subset_synced SELECT catalogid FROM sandbox.subset_delta;
   ```

   If it fails, run it again with the same delta table (and the same progress file, if one was used). Targets added to the target table while the copy runs are in the next delta.

Recommended settings for these runs:

- Keep the default `--chunk-size`: a delta smaller than the chunk size is copied in a single chunk.
- Don't use the progress file of the initial copy. `--progress` is not needed for a small delta; if used, use a new file for each delta.
- Use `--skip` for the tables in `all` mode that haven't changed (e.g. `catalogdb.version`), since they are read whole in every run. Tables like `sdss_id_flat` and `sdss_id_to_catalog` may have new rows for the new targets; use `where` to copy only those (for example, those with a primary key higher than the highest one on the destination).
- Don't use `--vacuum`: `VACUUM (FREEZE, ANALYZE)` of the large tables takes much longer than copying a small delta, and autovacuum is restored at the end of the run.

The update only inserts the rows that are missing on the destination: rows of targets already copied that changed on the source are not updated, and rows of targets removed from the target table are not deleted.

### Creating tables

With `--create-tables`, tables missing on the destination are created with the columns of the source table (types and `NOT NULL`) and its primary key, unique and exclusion constraints and indexes. Foreign keys, column defaults, check constraints and triggers are not copied. The table and its primary key are created before the copy; the other constraints and indexes are built after all the tables are copied, which is much faster. If the run is interrupted before that, the statements that create them are logged.

### Autovacuum

Autovacuum is disabled on the destination tables (and their TOAST tables) before the copy, and restored to its original setting at the end, also when the copy fails. With `--vacuum`, each table is vacuumed with `VACUUM (FREEZE, ANALYZE)` after all the tables are copied and before autovacuum is restored.

Ctrl-C (or `SIGTERM`) stops the copy at the next check, rolls back the current chunk and restores autovacuum. A statement running on a server, like the insert of a chunk, finishes first. A second Ctrl-C exits immediately and prints the statements that restore autovacuum.

### Performance

The time of a chunk is usually spent reading its rows on the source. For each catalogid of the chunk in the target table, the row of the table is looked up by index; if the table is large and not ordered by `catalogid`, each row is a random read from disk, and the speed is set by the number of reads in flight rather than by the bandwidth. PostgreSQL runs each query with a few parallel workers (by default at most 2, or `max_parallel_workers_per_gather`), each with one read in flight. `--source-workers N` raises that limit to `N` for the queries of the source, and lowers `min_parallel_index_scan_size` so that the planner actually uses more workers for a chunk (about 9 for chunks of 1,000,000 catalogids; larger chunks can use more). The total number of workers is limited by `max_parallel_workers` on the server, so they are shared with its other queries.
