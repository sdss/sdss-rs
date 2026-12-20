# Changelog

## Next release

### 🚀 New

- Initial version of the library of PostgreSQL tools for the SDSS databases.
- `Server`: parses libpq-style URIs (`postgresql://...` or `host=... dbname=...`) and connects, filling in a missing user from `$PGUSER`/`$USER` and a missing password from `.pgpass`, and using TLS if the server offers it.
- `pgpass`: password lookup in `$PGPASSFILE` or `~/.pgpass`, following the libpq rules.
- `count`: exact (`count(*)`) and estimated (`pg_class.reltuples`) row counts, with a fallback to the estimate after a timeout.
- `replication`: logical replication queries for subscriptions and their workers, per-table sync state, error stats, `COPY` progress, published tables, and replication slot health and lag.
- `catalog`: table columns and primary keys, and comparison of the columns of a table on two databases.
- `fmt`: thousands separators, byte sizes and durations.
- `TableName` and `quote_ident`: schema-qualified table names and SQL identifier quoting.
- `clap` feature, which derives `clap::ValueEnum` for `CountMode`.
