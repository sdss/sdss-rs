# sdss-db-subset

Copies to the pipelines database the rows of large catalogue tables on operations that are associated with a target in `targetdb.target`, skipping rows that pipelines already has.

## How tables are subset

- Tables with a `catalogid` column (`catalog`, `catalog_to_*`): rows whose `catalogid` is in `targetdb.target`.
- Other tables (e.g. `gaia_dr3_source`): rows whose primary key (or the column given for the table; see below) is matched by a row in the `catalog_to_*` table (`catalog_to_gaia_dr3_source`) whose `catalogid` is in `targetdb.target`. The primary key must be a single column, and the `catalog_to_*` table must have a column with the same name (e.g. `source_id`).

The catalogids of `targetdb.target` are split into chunks of `--chunk-size` distinct catalogids (1,000,000 by default; the first and last chunks are open-ended). Each table is copied one chunk at a time, and for each chunk, in its own transaction on pipelines:

1. The subset is streamed with `COPY (SELECT ...) TO STDOUT` on operations into `COPY ... FROM STDIN` on pipelines, into a temporary table (`ON COMMIT DROP`). Binary `COPY` is used when the column types match on both servers; otherwise text.
2. The temporary table is analysed and its rows are inserted into the final table with `WHERE NOT EXISTS` on the primary key (on pipelines, or on operations if pipelines has none) and `ON CONFLICT DO NOTHING`. `catalog_to_<name>` tables, which have no primary key, use `catalogid` and the column named like the primary key of `<name>` instead (e.g. `catalogid, source_id`). Tables listed in [`src/table_keys.txt`](src/table_keys.txt) (`[schema.]table:column[,column...]`) use those columns instead; this is needed for tables without a primary key, such as `gaia_dr3_xp_params`.

The catalogid range is applied both to `targetdb.target` and to the `catalogid` column it is matched with (of the table itself or of its `catalog_to_*` table), so the indexes on that column can be used.

If a chunk fails, nothing is changed for that chunk, but earlier chunks stay committed; rerunning skips their rows when inserting (they are still streamed again). The remaining chunks of that table are skipped, the other tables are still copied, and the command exits with an error at the end. A row reachable from catalogids in more than one chunk is copied by the first chunk and skipped by the others.

The table must already exist on pipelines, with the same columns as on operations (in any order). Column types may differ if they convert in text form.

## Installation

```console
cargo install --git https://github.com/sdss/sdss-rs sdss-db-subset
```

This installs the `sdss-db-subset` binary in `~/.cargo/bin`. See the [main README](../../README.md#installing-the-command-line-tools) for how to install a specific version or to a different location.

## Usage

```console
sdss-db-subset --table catalog,catalog_to_gaia_dr3_source,gaia_dr3_source
sdss-db-subset --dry-run --table gaia_dr3_source   # print the SQL (first chunk) only
```

Tables are given as `[schema.]table[:[schema.]catalog_to_table[:column]]`. The schema defaults to `catalogdb`. For tables without a `catalogid` column, `catalog_to_table` is the table that links them to catalogids and `column` is the column of the table matched with it (the primary key by default). If a table is given without a `catalog_to_table`, its link is looked up in [`src/table_links.txt`](src/table_links.txt), and otherwise defaults to `catalog_to_<table>` in the same schema with the primary key. For example, the Gaia DR3 neighbourhood tables are linked there to `catalog_to_gaia_dr3_source` by `source_id`.

Without `--table`, the tables in [`src/default_tables.txt`](src/default_tables.txt) are copied, in order. Both files (and `src/table_keys.txt`) have one table per line, in the syntax above, with blank lines and `#` comments ignored. They are embedded in the binary, so rebuild after editing them. If the tables on pipelines have foreign keys, list `catalog` first.

| Option | Environment variable | Default |
|---|---|---|
| `--operations-uri` | `SDSS_DB_SUBSET_OPERATIONS_URI` | `postgresql://sdss_user@operations.sdss.org:5432/sdss6db` |
| `--pipelines-uri` | `SDSS_DB_SUBSET_PIPELINES_URI` | `postgresql://sdss_user@pipelines.sdss.org:5432/sdss6db` |
| `-t`, `--table` (repeatable, comma-separated) | | `src/default_tables.txt` |
| `--target-table` | `SDSS_DB_SUBSET_TARGET_TABLE` | `targetdb.target` |
| `-c`, `--chunk-size` (catalogids per chunk; `0` for none) | `SDSS_DB_SUBSET_CHUNK_SIZE` | `1000000` |
| `--text` (always use text `COPY`) | | off |
| `--work-mem` (for the insert on pipelines) | `SDSS_DB_SUBSET_WORK_MEM` | server default |
| `-n`, `--dry-run` | | off |
| `--connect-timeout` (s) | `SDSS_DB_SUBSET_CONNECT_TIMEOUT` | `10` |
| `-v`, `--verbose` (also logs the SQL) | | off |

URIs use the libpq format. Passwords not in the URI are read from `~/.pgpass` (or `$PGPASSFILE`).
