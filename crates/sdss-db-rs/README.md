# sdss-db-rs

General PostgreSQL tools for the SDSS databases, shared by the tools in this workspace. Built on the synchronous [`postgres`](https://docs.rs/postgres) crate, which it re-exports.

| Item | What it does |
|---|---|
| `Server` | Parses a libpq-style URI (`postgresql://user@host:port/db` or `host=... dbname=...`) and connects. Fills in a missing user from `$PGUSER`/`$USER` and a missing password from `.pgpass`. Uses TLS if the server offers it, without verifying the certificate (like libpq's `prefer`). |
| `pgpass` | Looks up passwords in `$PGPASSFILE` or `~/.pgpass`, following the libpq rules. |
| `count` | Exact (`count(*)`) and estimated (`pg_class.reltuples`) row counts. Exact counts can fall back to the estimate after a timeout. |
| `replication` | Logical replication queries: subscriptions and their workers, per-table sync state, error stats, `COPY` progress, published tables and slot lag. |
| `fmt` | Thousands separators, byte sizes and durations. |
| `TableName`, `quote_ident` | Schema-qualified table names and SQL identifier quoting. |

## Usage

From another crate in this workspace:

```toml
[dependencies]
sdss-db-rs = { workspace = true }
```

From another project:

```toml
[dependencies]
sdss-db-rs = { git = "https://github.com/sdss/sdss-rs" }
```

```rust
use std::time::Duration;

use sdss_db::count::{CountMode, count_rows};
use sdss_db::{Server, TableName};

let server = Server::new("operations", "postgresql://sdss_user@operations.sdss.org/sdss6db", Duration::from_secs(10))?;
let mut client = server.connect()?;
let counts = count_rows(
    &mut client,
    &[TableName::new("targetdb", "carton")],
    CountMode::Exact,
    Duration::from_secs(120),
);
```

## Features

- `clap`: derives `clap::ValueEnum` for `CountMode`, so it can be used directly as a CLI option.
