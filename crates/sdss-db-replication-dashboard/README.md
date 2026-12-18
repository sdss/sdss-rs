# sdss-db-replication-dashboard

Generates a static HTML page with the status of the logical replication between the SDSS-VI databases.

The page has one section per replication flow. The flows are **Operations → Pipelines**, **Operations → APO** and **APO → Operations**. The APO flows are only queried if the URI of the APO server is given (see below); otherwise they are shown as "Not populated yet".

## Installation

```console
cargo install --git https://github.com/sdss/sdss-rs sdss-db-replication-dashboard
```

This installs the `sdss-db-replication-dashboard` binary in `~/.cargo/bin`. See the [main README](../../README.md#installing-the-command-line-tools) for how to install a specific version or to a different location.

## Usage

```console
sdss-db-replication-dashboard --output-dir /var/www/replication
```

This writes `index.html` to the output directory. The file is replaced atomically, so it is safe to run from cron while a web server serves the directory.

| Option | Environment variable | Default |
| --- | --- | --- |
| `--operations-uri` | `REPLICATION_DASHBOARD_OPERATIONS_URI` | `postgresql://sdss_user@operations.sdss.org:5432/sdss6db` |
| `--pipelines-uri` | `REPLICATION_DASHBOARD_PIPELINES_URI` | `postgresql://sdss_user@pipelines.sdss.org:5432/sdss6db` |
| `--apo-uri` | `REPLICATION_DASHBOARD_APO_URI` | none (APO flows are not queried) |
| `-o`, `--output-dir` | `REPLICATION_DASHBOARD_OUTPUT_DIR` | `.` |
| `--subscription` | `REPLICATION_DASHBOARD_SUBSCRIPTIONS` (comma-separated) | all subscriptions on the target |
| `--row-counts exact\|estimate` | `REPLICATION_DASHBOARD_ROW_COUNTS` | `exact` |
| `--count-timeout` (s) | `REPLICATION_DASHBOARD_COUNT_TIMEOUT` | `120` |
| `--connect-timeout` (s) | `REPLICATION_DASHBOARD_CONNECT_TIMEOUT` | `10` |
| `--state-file` | `REPLICATION_DASHBOARD_STATE_FILE` | `$XDG_STATE_HOME/sdss-db-replication-dashboard/state.json` |
| `--mismatch-checks` | `REPLICATION_DASHBOARD_MISMATCH_CHECKS` | `3` |
| `--stale-after` (min) | `REPLICATION_DASHBOARD_STALE_AFTER` | `60` |

URIs use the libpq format, either `postgresql://user@host:port/dbname` or `host=... dbname=...`. If a URI has no password, it is read from `~/.pgpass` (or `$PGPASSFILE`), using the libpq matching rules. TLS follows `sslmode` (default `prefer`); as in libpq, the server certificate isn't verified.

## How the status is determined

On the **target** (subscriber):

- `pg_subscription` and `pg_stat_subscription` give each subscription and whether its apply worker is running.
- `pg_subscription_rel` gives the list of tables and their sync state: `r` is *Synced*, and `i`, `d`, `f` and `s` are *In progress*.
- `pg_stat_progress_copy` gives the rows copied so far for tables in the initial copy.
- `pg_stat_subscription_stats` gives apply and sync error counts (PostgreSQL 15 or later). These counters keep growing until the statistics are reset, so only errors that are new since the previous run are flagged, in red and in a banner. The totals are shown in grey. The first run only records the counters, so errors from before the dashboard was set up aren't flagged.

On the **source** (publisher):

- `pg_publication_tables` lists the published tables. A table that is published but not in the subscription is an *Error*, which usually means `REFRESH PUBLICATION` hasn't been run.
- `pg_replication_slots` gives the slot's health and its lag in bytes. A missing slot, or one whose `wal_status` is `lost`, means replication is broken and the subscription has to be recreated, so it is shown as an error. `unreserved` (about to be lost) is a warning, and `extended` is an amber label on the subscription line.
- `pg_stat_replication.replay_lag` gives the lag as a time, shown as e.g. "lag <1 s (24 B)". It's `NULL` while replication is idle, and hidden from roles without `pg_read_all_stats`. In both cases only the bytes are shown. To see it, run `GRANT pg_read_all_stats TO sdss_user;` on the source.

On **both** servers, the columns of each table are compared (`pg_attribute`). Schema changes aren't replicated, so:

- a column on the source that is missing on the target makes the table an *Error*, because the apply worker fails as soon as a change arrives;
- extra columns on the target, or columns with different types, get a note.

A table missing on either side is also an *Error*. If the source can't be reached, the target's state is still shown, along with an error banner.

### Stale page

The page has a small script that shows a banner when it is older than `--stale-after` minutes, for example if the job that regenerates it has stopped. Set `--stale-after` to a few times the interval at which the dashboard runs.

### Row count mismatches

A difference in row counts can be ordinary replication lag, so a single mismatch isn't treated as an error. The tool records mismatches in a state file (`--state-file`) and counts how many consecutive runs each synced table's exact counts have differed:

- Below `--mismatch-checks` (default 3), the table stays *Synced* with a note such as "Row counts differ (1 of 3 checks before error)".
- At the threshold, the table becomes an *Error*, with a note saying how long the mismatch has lasted.
- A run in which the counts match resets the count. A run that can't compare exact counts (estimated counts, a failed count or a table not in the `r` state) leaves it unchanged.
- If a flow can't be collected, for example because the server is down, its entries are kept. Tables that disappear from a flow are forgotten.

The same state file stores the last error counters of each subscription (see above).

The state file sits outside the output directory by default so the web server doesn't serve it. With `--row-counts estimate` no exact counts are compared, so mismatches are never escalated.

Exact counts use `count(*)`, with a statement timeout of `--count-timeout`. If a count times out, the planner estimate (`pg_class.reltuples`) is shown instead, prefixed with `~`.

The `sdss_user` role needs `SELECT` on the replicated tables on both servers. The catalogue views above are readable by regular users. `subconninfo` isn't, so it isn't queried.

## Development

```console
# Run from the workspace root
cargo run -p sdss-db-replication-dashboard -- --verbose --row-counts estimate -o /tmp/dashboard
cargo test -p sdss-db-replication-dashboard
```

The page template is [`templates/replication_status.html.j2`](templates/replication_status.html.j2), rendered with [minijinja](https://docs.rs/minijinja) and embedded in the binary at compile time.

The database code (connections, `.pgpass`, row counts and replication queries) lives in the [`sdss-db`](../sdss-db/) library crate.
