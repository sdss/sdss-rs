//! `sdss-db-subset`: copy the subset of large catalogue tables associated with a set of
//! targets from a source to a destination database.

mod autovacuum;
mod chunks;
mod cli;
mod config;
mod copy;
mod create;
mod generate;
mod interrupt;
mod plan;
mod progress;
mod relations;

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use clap::Parser;
use sdss_db::postgres::Client;
use sdss_db::{Server, TableName};
use simplelog::{ColorChoice, ConfigBuilder, LevelFilter, TermLogger, TerminalMode};

use crate::chunks::{CatalogidRange, catalogid_ranges};
use crate::cli::Cli;
use crate::config::Config;
use crate::copy::copy_table;
use crate::plan::{CheckOptions, Plan, Subset};
use crate::progress::Progress;

/// Catalogid ranges of each target table.
type Ranges = BTreeMap<TableName, Vec<CatalogidRange>>;

/// The catalogid ranges a table is copied in: those of its target table, or a single
/// chunk for the tables that are copied whole.
fn table_ranges<'a>(plan: &Plan, ranges: &'a Ranges) -> &'a [CatalogidRange] {
    const ALL: &[CatalogidRange] = &[CatalogidRange::ALL];
    match plan.subset.target() {
        Some(target) => &ranges[target],
        None => ALL,
    }
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    let level = if cli.debug {
        LevelFilter::Debug
    } else {
        LevelFilter::Info
    };
    TermLogger::init(
        level,
        ConfigBuilder::new()
            .add_filter_allow_str(env!("CARGO_CRATE_NAME"))
            .add_filter_allow_str("sdss_db")
            .set_thread_level(LevelFilter::Off)
            .build(),
        TerminalMode::Stderr,
        ColorChoice::Auto,
    )?;
    interrupt::install().context("failed to install the Ctrl-C handler")?;

    let connect_timeout = Duration::from_secs(cli.connect_timeout);
    let source = Server::new("source", &cli.source, connect_timeout)?;
    if cli.catalog_schema.is_some() && cli.generate_config.is_none() {
        bail!("--catalog-schema only applies to --generate-config");
    }
    if let Some(output) = &cli.generate_config {
        let schema = cli.catalog_schema.as_deref().unwrap_or("catalogdb");
        return generate_config(&source, schema, output);
    }

    // Both are required by the CLI without --generate-config.
    let (Some(config_path), Some(destination)) = (&cli.config, &cli.destination) else {
        bail!("CONFIG and --destination are required");
    };
    let config = Config::load(config_path)?;
    check_skipped(&config, &cli.skip)?;
    log::info!(
        "Starting sdss-db-subset v{}",
        env!("CARGO_PKG_VERSION")
    );

    let destination = Server::new("destination", destination, connect_timeout)?;
    log::info!("Copying from the {source} to the {destination}.");
    let mut clients = Clients::connect(&source, &destination, cli.source_workers)?;

    log::info!(
        "Checking the {} table(s) in {}.",
        config.tables.len(),
        crate::config::display_name(config_path)
    );
    let plans = plan::check(
        &mut clients.source,
        &mut clients.destination,
        &config,
        CheckOptions {
            create_tables: cli.create_tables,
            text: cli.text,
        },
    )?;
    log::info!("The configuration is valid.");
    let plans = remove_skipped(plans, &cli.skip);

    let ranges = split_catalogids(&mut clients.source, &plans, cli.chunk_size)?;
    if cli.dry_run {
        for plan in &plans {
            print_plan(plan, table_ranges(plan, &ranges));
        }
        return Ok(());
    }

    let progress = match &cli.progress {
        Some(path) => {
            let progress = Progress::open(path)?;
            log::info!(
                "Recording the chunks copied in {}.",
                path.display()
            );
            Some(progress)
        }
        None => None,
    };

    create_tables(&mut clients.destination, &plans)?;

    let tables: Vec<TableName> = plans.iter().map(|plan| plan.table.clone()).collect();
    let guard = autovacuum::Guard::disable(&destination, &mut clients.destination, &tables)?;
    let result = run(
        &cli,
        &source,
        &destination,
        clients,
        &plans,
        &ranges,
        progress,
    );
    let restored = guard.restore();

    match (result, restored) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(err), Ok(())) | (Ok(()), Err(err)) => Err(err),
        (Err(err), Err(restore_err)) => {
            log::error!("{restore_err:#}");
            Err(err)
        }
    }
}

/// Copies the tables, creates the deferred indexes of the tables created by this run and
/// vacuums the tables if asked to. Errors in a table are logged and the next one is still
/// processed; the error returned at the end lists them.
fn run(
    cli: &Cli,
    source: &Server,
    destination: &Server,
    mut clients: Clients,
    plans: &[Plan],
    ranges: &Ranges,
    mut progress: Option<Progress>,
) -> anyhow::Result<()> {
    let mut failed = Vec::new();

    for (i, plan) in plans.iter().enumerate() {
        if interrupt::is_interrupted() {
            break;
        }
        let table = &plan.table;
        let label = format!("[{}/{}] {table}", i + 1, plans.len());
        let table_ranges = table_ranges(plan, ranges);
        let done = progress.as_ref().map_or(0, |progress| {
            table_ranges
                .iter()
                .filter(|range| progress.is_done(table, range))
                .count()
        });
        if let Some(progress) = &progress
            && done == table_ranges.len()
        {
            log::info!(
                "{label}: already copied (in {}); skipped.",
                progress.path().display()
            );
            continue;
        }
        if table_ranges.len() > 1 {
            log::info!(
                "{label}: copying in {} chunks.",
                table_ranges.len()
            );
        } else {
            log::info!("{label}: copying.");
        }
        if done > 0 {
            log::info!("{label}: skipping {done} chunk(s) already copied.");
        }
        let result = copy_table(
            &mut clients.source,
            &mut clients.destination,
            plan,
            table_ranges,
            cli.work_mem.as_deref(),
            progress.as_mut(),
            &label,
        );
        match result {
            Ok(stats) => log::info!("{label}: done; {}.", stats.summary()),
            Err(err) => {
                log::error!("{label}: {err:#}");
                failed.push(format!("{table} (copy)"));
                // A failure in the middle of a COPY can leave a connection in an
                // unusable state, so start the next table with new ones.
                clients = Clients::connect(source, destination, cli.source_workers)?;
            }
        }
    }

    // Indexes of the tables created by this run, built now that they are full.
    for plan in plans {
        let Some(ddl) = &plan.create else { continue };
        if ddl.indexes.is_empty() {
            continue;
        }
        if interrupt::is_interrupted() {
            log::warn!(
                "{}: the indexes were not created. Create them with:\n{};",
                plan.table,
                ddl.indexes.join(";\n")
            );
            continue;
        }
        log::info!(
            "{}: creating {} index(es).",
            plan.table,
            ddl.indexes.len()
        );
        let start = Instant::now();
        for sql in &ddl.indexes {
            log::debug!("destination: {sql}");
            if let Err(err) = clients.destination.batch_execute(sql) {
                log::error!(
                    "{}: failed to create an index ({sql}): {err}",
                    plan.table
                );
                failed.push(format!("{} (index)", plan.table));
                clients = Clients::connect(source, destination, cli.source_workers)?;
            }
        }
        log::info!(
            "{}: indexes created in {}.",
            plan.table,
            sdss_db::fmt::seconds(start.elapsed().as_secs_f64())
        );
    }

    if cli.vacuum && !interrupt::is_interrupted() {
        for plan in plans {
            if interrupt::is_interrupted() {
                break;
            }
            let sql = plan.vacuum_sql();
            log::info!("{}: vacuuming.", plan.table);
            log::debug!("destination: {sql}");
            let start = Instant::now();
            match clients.destination.batch_execute(&sql) {
                Ok(()) => log::info!(
                    "{}: vacuumed in {}.",
                    plan.table,
                    sdss_db::fmt::seconds(start.elapsed().as_secs_f64())
                ),
                Err(err) => {
                    log::error!("{}: failed to vacuum: {err}", plan.table);
                    failed.push(format!("{} (vacuum)", plan.table));
                    clients = Clients::connect(source, destination, cli.source_workers)?;
                }
            }
        }
    }

    interrupt::check()?;
    if !failed.is_empty() {
        bail!(
            "{} step(s) failed: {}",
            failed.len(),
            failed.join(", ")
        );
    }
    log::info!("All {} tables done.", plans.len());
    Ok(())
}

/// Splits the catalogids of each target table into chunks.
/// Fails if a table to skip is not in the configuration.
fn check_skipped(config: &Config, skip: &[TableName]) -> anyhow::Result<()> {
    let missing: Vec<String> = skip
        .iter()
        .filter(|table| !config.tables.iter().any(|t| &t.table == *table))
        .map(ToString::to_string)
        .collect();
    if !missing.is_empty() {
        bail!(
            "--skip: not in the configuration: {}",
            missing.join(", ")
        );
    }
    Ok(())
}

/// Removes the tables to skip from the plans, once checked, so that they are not
/// touched on the destination. The plans of the tables that join with them keep their
/// subsets.
fn remove_skipped(plans: Vec<Plan>, skip: &[TableName]) -> Vec<Plan> {
    if skip.is_empty() {
        return plans;
    }
    let (skipped, plans): (Vec<Plan>, Vec<Plan>) = plans
        .into_iter()
        .partition(|plan| skip.contains(&plan.table));
    log::info!(
        "Skipping {} table(s): {}.",
        skipped.len(),
        skipped
            .iter()
            .map(|plan| plan.table.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
    plans
}

fn split_catalogids(
    source: &mut Client,
    plans: &[Plan],
    chunk_size: u64,
) -> anyhow::Result<Ranges> {
    let mut ranges = Ranges::new();
    for plan in plans {
        let Some(target) = plan.subset.target() else {
            continue;
        };
        if ranges.contains_key(target) {
            continue;
        }
        let target_ranges = catalogid_ranges(source, target, chunk_size)
            .with_context(|| format!("failed to split the catalogids of {target}"))?;
        log::info!(
            "Copying in {} chunk(s) of up to {} catalogids of {target}.",
            target_ranges.len(),
            sdss_db::fmt::thousands(i64::try_from(chunk_size).unwrap_or(i64::MAX)),
        );
        ranges.insert(target.clone(), target_ranges);
    }
    Ok(ranges)
}

/// Creates the tables missing on the destination, with their primary key. Each table
/// is created in its own transaction.
fn create_tables(destination: &mut Client, plans: &[Plan]) -> anyhow::Result<()> {
    for plan in plans {
        let Some(ddl) = &plan.create else { continue };
        let mut tx = destination.transaction()?;
        for sql in ddl.before_copy() {
            log::debug!("destination: {sql}");
            tx.batch_execute(sql)
                .with_context(|| format!("failed to create {}", plan.table))?;
        }
        tx.commit()?;
        log::info!("{}: created on the destination.", plan.table);
    }
    Ok(())
}

/// Writes a configuration generated from the source to `output` (`-` for standard
/// output). Doesn't overwrite an existing file.
fn generate_config(source: &Server, schema: &str, output: &Path) -> anyhow::Result<()> {
    let mut client = source.connect()?;
    let tables = generate::read_schema(&mut client, schema)
        .with_context(|| format!("failed to read the {schema} schema of the {source}"))?;
    let yaml = generate::generate(&tables, schema, source)?;
    if output == Path::new("-") {
        std::io::stdout().write_all(yaml.as_bytes())?;
        return Ok(());
    }
    std::fs::File::create_new(output)
        .and_then(|mut file| file.write_all(yaml.as_bytes()))
        .with_context(|| format!("failed to write {}", output.display()))?;
    log::info!("Configuration written to {}.", output.display());
    Ok(())
}

struct Clients {
    source: Client,
    destination: Client,
}

impl Clients {
    /// Connects to both servers. `source_workers` sets the parallel workers of the
    /// queries on the source (see [`source_settings_sql`]).
    fn connect(
        source: &Server,
        destination: &Server,
        source_workers: Option<u32>,
    ) -> anyhow::Result<Self> {
        let mut source_client = source.connect()?;
        if let Some(workers) = source_workers {
            let sql = source_settings_sql(workers);
            log::debug!("source: {sql}");
            source_client
                .batch_execute(&sql)
                .context("failed to set the parallel workers on the source")?;
        }
        Ok(Self {
            source: source_client,
            destination: destination.connect()?,
        })
    }
}

/// Session settings for up to `workers` parallel workers per query on the source. The
/// planner chooses the number of workers of a parallel index scan from the size of the
/// index range, about 4 or 5 for a chunk of 1,000,000 catalogids whatever
/// `max_parallel_workers_per_gather` is, so `min_parallel_index_scan_size` is lowered to
/// one page too.
fn source_settings_sql(workers: u32) -> String {
    format!(
        "SET max_parallel_workers_per_gather = {workers}; \
         SET min_parallel_index_scan_size = '8kB'"
    )
}

/// Prints the statements that would be run for a table, for the first chunk.
fn print_plan(plan: &Plan, ranges: &[CatalogidRange]) {
    let first = ranges.first().copied().unwrap_or(CatalogidRange::ALL);
    let subset = match (&plan.subset, plan.subset.target()) {
        (Subset::All { filter: None }, _) => "all rows".to_owned(),
        (
            Subset::All {
                filter: Some(filter),
            },
            _,
        ) => format!("rows where {filter}"),
        (_, Some(target)) => format!("subset of {target}"),
        (Subset::Join { join, .. }, None) => format!("rows that join with {join}"),
        (Subset::Catalogid { .. }, None) => unreachable!("catalogid subsets have a target"),
    };
    println!(
        "-- {} ({subset}; key: {})",
        plan.table,
        plan.key.join(", ")
    );
    if let Some(ddl) = &plan.create {
        println!("-- on the destination, before copying:");
        for sql in ddl.before_copy() {
            println!("{sql};");
        }
    }
    if ranges.len() > 1 {
        println!("-- chunk 1 of {} ({first}):", ranges.len());
    }
    println!("-- on the source:");
    println!("{};", plan.copy_out_sql(&first));
    println!("-- on the destination, in one transaction per chunk:");
    println!("{};", plan.create_staging_sql());
    println!("{};", plan.copy_in_sql());
    println!("{};", plan.analyze_staging_sql());
    if let Some(sql) = Plan::insert_settings_sql(plan::NESTLOOP_THRESHOLD + 1) {
        println!(
            "-- if the chunk has more than {} rows:",
            sdss_db::fmt::thousands(plan::NESTLOOP_THRESHOLD as i64)
        );
        println!("{sql};");
    }
    println!("{};", plan.insert_sql(&first));
    if let Some(ddl) = plan.create.as_ref().filter(|ddl| !ddl.indexes.is_empty()) {
        println!("-- on the destination, after copying all the tables:");
        for sql in &ddl.indexes {
            println!("{sql};");
        }
    }
    println!();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_settings() {
        assert_eq!(
            source_settings_sql(9),
            "SET max_parallel_workers_per_gather = 9; SET min_parallel_index_scan_size = '8kB'"
        );
    }

    #[test]
    fn skip_tables() {
        let config = Config::parse(
            "tables:\n\
             - {table: catalogdb.catalog_to_allwise, mode: catalogid}\n\
             - {table: catalogdb.allwise, mode: join, join: catalogdb.catalog_to_allwise}\n",
        )
        .unwrap();
        let catalog_to = TableName::new("catalogdb", "catalog_to_allwise");
        let allwise = TableName::new("catalogdb", "allwise");
        assert!(check_skipped(&config, std::slice::from_ref(&catalog_to)).is_ok());
        let err = check_skipped(&config, &[TableName::new("catalogdb", "gaia")]).unwrap_err();
        assert!(err.to_string().contains("catalogdb.gaia"));

        let subset = Subset::Catalogid {
            target: TableName::new("targetdb", "target"),
        };
        let plan = |table: &TableName| Plan {
            table: table.clone(),
            subset: subset.clone(),
            columns: vec![],
            key: vec![],
            format: plan::CopyFormat::Binary,
            create: None,
        };
        let plans = remove_skipped(
            vec![plan(&catalog_to), plan(&allwise)],
            &[catalog_to],
        );
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].table, allwise);
    }
}
