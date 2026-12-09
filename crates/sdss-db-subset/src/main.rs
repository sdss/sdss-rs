//! `sdss-db-subset`: copy the subset of large catalogue tables associated with the
//! targets in targetdb from operations to pipelines.

mod chunks;
mod cli;
mod copy;
mod plan;
mod tables;

use std::time::Duration;

use anyhow::{Context, bail};
use clap::Parser;
use sdss_db::Server;
use sdss_db::postgres::Client;
use simplelog::{ColorChoice, ConfigBuilder, LevelFilter, TermLogger, TerminalMode};

use crate::chunks::{CatalogidRange, catalogid_ranges};
use crate::cli::Cli;
use crate::copy::copy_table;
use crate::plan::Plan;
use crate::tables::TableSpec;

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    let level = if cli.verbose {
        LevelFilter::Debug
    } else {
        LevelFilter::Info
    };
    TermLogger::init(
        level,
        ConfigBuilder::new()
            .add_filter_allow_str(env!("CARGO_CRATE_NAME"))
            .add_filter_allow_str("sdss_db")
            .build(),
        TerminalMode::Mixed,
        ColorChoice::Auto,
    )?;

    let specs = if cli.tables.is_empty() {
        TableSpec::defaults().map_err(|err| anyhow::anyhow!("invalid default_tables.txt, {err}"))?
    } else {
        cli.tables.clone()
    };
    let links =
        TableSpec::links().map_err(|err| anyhow::anyhow!("invalid table_links.txt, {err}"))?;
    let specs: Vec<TableSpec> = specs
        .into_iter()
        .map(|spec| spec.with_link(&links))
        .collect();
    let keys =
        tables::table_keys().map_err(|err| anyhow::anyhow!("invalid table_keys.txt, {err}"))?;
    if specs.is_empty() {
        bail!("no tables to copy: use --table or add tables to default_tables.txt");
    }

    log::info!(
        "Starting sdss-db-subset v{}",
        env!("CARGO_PKG_VERSION")
    );

    let connect_timeout = Duration::from_secs(cli.connect_timeout);
    let operations = Server::new("operations", &cli.operations_uri, connect_timeout)?;
    let pipelines = Server::new("pipelines", &cli.pipelines_uri, connect_timeout)?;
    log::debug!("Servers: {operations}, {pipelines}");

    let mut clients = Clients::connect(&operations, &pipelines)?;
    let ranges = catalogid_ranges(
        &mut clients.operations,
        &cli.target_table,
        cli.chunk_size,
    )
    .with_context(|| {
        format!(
            "failed to split the catalogids of {}",
            cli.target_table
        )
    })?;
    log::info!(
        "Copying in {} chunk(s) of up to {} catalogids from {}.",
        ranges.len(),
        sdss_db::fmt::thousands(i64::try_from(cli.chunk_size).unwrap_or(i64::MAX)),
        cli.target_table
    );

    let mut failed = Vec::new();

    for spec in &specs {
        let table = &spec.table;
        let result = Plan::new(
            &mut clients.operations,
            &mut clients.pipelines,
            spec,
            keys.get(&spec.table).map(Vec::as_slice),
            &cli.target_table,
            cli.text,
        )
        .and_then(|plan| {
            if cli.dry_run {
                print_plan(&plan, &ranges);
                return Ok(());
            }
            log::info!("{table}: copying from operations.");
            copy_table(
                &mut clients.operations,
                &mut clients.pipelines,
                &plan,
                &ranges,
                cli.work_mem.as_deref(),
            )
            .map(|stats| {
                log::info!(
                    "{table}: done in {} ({} streamed); {} of {} rows were new.",
                    sdss_db::fmt::seconds(stats.elapsed.as_secs_f64()),
                    sdss_db::fmt::bytes(stats.bytes as f64),
                    sdss_db::fmt::thousands(stats.inserted as i64),
                    sdss_db::fmt::thousands(stats.copied as i64),
                );
            })
        });

        if let Err(err) = result {
            log::error!("{table}: {err:#}");
            failed.push(table.to_string());
            // A failure in the middle of a COPY can leave a connection in an unusable
            // state, so start the next table with new ones.
            clients = Clients::connect(&operations, &pipelines)?;
        }
    }

    if !failed.is_empty() {
        bail!(
            "{} of {} tables failed: {}",
            failed.len(),
            specs.len(),
            failed.join(", ")
        );
    }
    log::info!("All {} tables done.", specs.len());
    Ok(())
}

struct Clients {
    operations: Client,
    pipelines: Client,
}

impl Clients {
    fn connect(operations: &Server, pipelines: &Server) -> anyhow::Result<Self> {
        Ok(Self {
            operations: operations.connect()?,
            pipelines: pipelines.connect()?,
        })
    }
}

/// Prints the statements that would be run for a table, for the first chunk.
fn print_plan(plan: &Plan, ranges: &[CatalogidRange]) {
    let first = ranges.first().copied().unwrap_or(CatalogidRange::ALL);
    println!("-- {} (key: {})", plan.table, plan.key.join(", "));
    if ranges.len() > 1 {
        println!("-- chunk 1 of {} ({first}):", ranges.len());
    }
    println!("-- on operations:");
    println!("{};", plan.copy_out_sql(&first));
    println!("-- on pipelines, in one transaction per chunk:");
    println!("{};", plan.create_staging_sql());
    println!("{};", plan.copy_in_sql());
    println!("{};", plan.analyze_staging_sql());
    println!("{};", plan.insert_sql());
    println!();
}
