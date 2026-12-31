//! Command-line interface definition.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::s3::{BucketUrl, Endpoint};

/// Largest number of objects transferred at a time.
pub const MAX_JOBS: u64 = 64;

/// Moves the Parquet confSummary files to an S3 bucket, and syncs the bucket to a local
/// directory.
///
/// The credentials are given with `--access-key` and `--secret-key` (or their environment
/// variables) or, if not given, read from `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`.
/// A session token for temporary credentials is read from `AWS_SESSION_TOKEN`.
#[derive(Debug, Parser)]
#[command(version, about, long_about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,

    /// Log debug messages.
    #[arg(long, global = true)]
    pub debug: bool,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    Watch(WatchArgs),
    Sync(SyncArgs),
    Check(CheckArgs),
}

/// Options to connect to the bucket, shared by all the commands.
#[derive(Debug, Args)]
#[command(next_help_heading = "S3 options")]
pub struct S3Args {
    /// Bucket, and optionally a prefix for the keys, as `s3://<bucket>[/<prefix>]`.
    #[arg(short, long, env = "SDSS_CONFSUMMARY_S3_BUCKET", value_name = "URL")]
    pub bucket: BucketUrl,

    /// Access key of the credentials [default: $AWS_ACCESS_KEY_ID].
    #[arg(
        long,
        env = "SDSS_CONFSUMMARY_S3_ACCESS_KEY",
        value_name = "KEY",
        hide_env_values = true
    )]
    pub access_key: Option<String>,

    /// Secret key of the credentials [default: $AWS_SECRET_ACCESS_KEY]. Prefer the
    /// environment variable: a value given in the command line is visible to other users
    /// of the host.
    #[arg(
        long,
        env = "SDSS_CONFSUMMARY_S3_SECRET_KEY",
        value_name = "KEY",
        hide_env_values = true
    )]
    pub secret_key: Option<String>,

    /// URL of the S3 service, for S3-compatible services other than AWS
    /// (`https://<host>[:<port>]`) [default: the AWS endpoint of the region].
    #[arg(long, env = "AWS_ENDPOINT_URL", value_name = "URL")]
    pub endpoint_url: Option<Endpoint>,

    /// Region of the bucket.
    #[arg(
        long,
        env = "AWS_REGION",
        value_name = "REGION",
        default_value = "us-east-1"
    )]
    pub region: String,

    /// Address objects as `<endpoint>/<bucket>/<key>` instead of
    /// `<bucket>.<endpoint>/<key>`. Often needed by S3-compatible services.
    #[arg(long, env = "SDSS_CONFSUMMARY_S3_PATH_STYLE")]
    pub path_style: bool,

    /// Timeout of each request to S3, including the transfer of the object, in seconds.
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = 60,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    pub timeout: u64,
}

/// Watches a directory for Parquet confSummary files and moves them to the bucket.
///
/// The directory is polled at a fixed interval, which also works on NFS. Each
/// `confSummary*.parquet` file is uploaded to
/// `<bucket>/<prefix>/summary_files/<observatory>/<NNN>XXX/<NNNN>XX/<file name>`, grouped
/// by the thousands and hundreds of its configuration ID as in `sdsscore`. The
/// observatory and the configuration ID are read from the file. The file is deleted once
/// the object in the bucket is confirmed to match it. Files that fail are kept and
/// retried, waiting longer after each failure. With `--local-copy`, each uploaded file is
/// also copied to a local directory before it is deleted.
#[derive(Debug, Args)]
pub struct WatchArgs {
    /// Directory to watch.
    #[arg(
        short,
        long,
        env = "SDSS_CONFSUMMARY_S3_WATCH_DIRECTORY",
        value_name = "PATH"
    )]
    pub directory: PathBuf,

    /// Seconds between polls of the directory.
    #[arg(
        long,
        env = "SDSS_CONFSUMMARY_S3_WATCH_INTERVAL",
        value_name = "SECONDS",
        default_value_t = 5,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    pub interval: u64,

    /// Seconds since a file was last modified before it is uploaded.
    #[arg(
        long,
        env = "SDSS_CONFSUMMARY_S3_WATCH_MIN_AGE",
        value_name = "SECONDS",
        default_value_t = 2
    )]
    pub min_age: u64,

    /// Number of files uploaded at a time.
    #[arg(
        short,
        long,
        env = "SDSS_CONFSUMMARY_S3_WATCH_JOBS",
        value_name = "N",
        default_value_t = 8,
        value_parser = clap::value_parser!(u64).range(1..=MAX_JOBS)
    )]
    pub jobs: u64,

    /// Existing local directory where each file is also copied after it is uploaded, with
    /// the same path as in the bucket (without the prefix). A copy that fails is logged
    /// but not retried, and never keeps the files from being moved to the bucket.
    #[arg(
        long,
        env = "SDSS_CONFSUMMARY_S3_WATCH_LOCAL_COPY",
        value_name = "PATH"
    )]
    pub local_copy: Option<PathBuf>,

    /// Process the files in the directory once and exit, with an error if any failed.
    #[arg(long)]
    pub once: bool,

    #[command(flatten)]
    pub s3: S3Args,
}

/// Copies the objects in the bucket to a local directory, skipping those already copied.
///
/// Every object under the prefix is copied to `<directory>/<key relative to the
/// prefix>`, and the modification time of the copy is set to the time the object was last
/// modified. Objects whose copy has the same size and modification time are skipped, so
/// only new and changed objects are downloaded. Files in the directory that are not in
/// the bucket are left alone. Exits with an error if any object failed, after trying all
/// of them.
#[derive(Debug, Args)]
pub struct SyncArgs {
    /// Directory to copy the objects to. It is created if it does not exist.
    #[arg(
        short,
        long,
        env = "SDSS_CONFSUMMARY_S3_SYNC_DIRECTORY",
        value_name = "PATH"
    )]
    pub directory: PathBuf,

    /// Number of objects downloaded at a time.
    #[arg(
        short,
        long,
        env = "SDSS_CONFSUMMARY_S3_SYNC_JOBS",
        value_name = "N",
        default_value_t = 8,
        value_parser = clap::value_parser!(u64).range(1..=MAX_JOBS)
    )]
    pub jobs: u64,

    #[command(flatten)]
    pub s3: S3Args,
}

/// Tests the connection to the bucket and that the credentials can write to it.
///
/// Uploads a small object, `.sdss-confsummary-s3-check` under the prefix, checks it as
/// `watch` checks the files, and tries to delete it (if it can't be deleted, it is left
/// in the bucket with a warning).
#[derive(Debug, Args)]
pub struct CheckArgs {
    #[command(flatten)]
    pub s3: S3Args,
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn verify() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parse() {
        let cli = Cli::try_parse_from([
            "sdss-confsummary-s3",
            "watch",
            "-d",
            "/data/staging",
            "-b",
            "s3://bucket/prefix",
            "--endpoint-url",
            "https://s3.example.org",
            "--local-copy",
            "/data/copy",
            "--once",
            "--debug",
        ])
        .unwrap();
        assert!(cli.debug);
        let Command::Watch(args) = cli.command else {
            panic!("not watch");
        };
        assert_eq!(args.directory, PathBuf::from("/data/staging"));
        assert_eq!(args.s3.bucket.prefix, "prefix");
        assert!(args.s3.endpoint_url.is_some());
        assert_eq!(args.local_copy, Some(PathBuf::from("/data/copy")));
        assert!(args.once);
        assert_eq!(args.jobs, 8);
        assert!(
            Cli::try_parse_from([
                "sdss-confsummary-s3",
                "watch",
                "-d",
                "/data",
                "-b",
                "bucket",
            ])
            .is_err()
        );

        let cli = Cli::try_parse_from([
            "sdss-confsummary-s3",
            "sync",
            "-b",
            "s3://bucket",
            "-d",
            "/data/sdsscore",
            "-j",
            "2",
        ])
        .unwrap();
        let Command::Sync(args) = cli.command else {
            panic!("not sync");
        };
        assert_eq!(args.directory, PathBuf::from("/data/sdsscore"));
        assert_eq!(args.jobs, 2);
        assert!(
            Cli::try_parse_from([
                "sdss-confsummary-s3",
                "sync",
                "-b",
                "s3://b",
                "-d",
                "/d",
                "-j",
                "0"
            ])
            .is_err()
        );

        // check does not need a directory.
        let cli = Cli::try_parse_from(["sdss-confsummary-s3", "check", "-b", "s3://b"]).unwrap();
        assert!(matches!(cli.command, Command::Check(_)));
        assert!(Cli::try_parse_from(["sdss-confsummary-s3", "-b", "s3://b"]).is_err());
    }
}
