# Changelog

## Next release

### 🚀 New

- Initial version: generates a static HTML page with the status of the logical replication between the SDSS-VI databases, with one section per replication flow.
- **Operations → Pipelines**, **Operations → APO** and **APO → Operations** flows. The APO flows are only queried if `--apo-uri` is given; otherwise they are shown as "Not populated yet".
- Per-table sync state, rows copied during the initial copy, and exact or estimated row counts (`--row-counts`, `--count-timeout`).
- Replication slot health and lag, apply and sync errors, tables published but missing from the subscription, and column differences between the source and the target.
- State file (`--state-file`) kept between runs, so that only new errors and row count mismatches that persist for `--mismatch-checks` runs are flagged.
- Warning on the page when it has not been regenerated in `--stale-after` minutes.
