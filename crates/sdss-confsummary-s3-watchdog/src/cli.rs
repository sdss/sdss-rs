//! Command-line interface definition.

use std::path::PathBuf;

use clap::Parser;

use crate::s3::{BucketUrl, Endpoint};

/// Watches a directory for Parquet confSummary files and moves them to an S3 bucket.
///
/// The directory is polled at a fixed interval, which also works on NFS. Each
/// `confSummary*.parquet` file is uploaded to
/// `<bucket>/<prefix>/summary_files/<observatory>/<NNN>XXX/<NNNN>XX/<file name>`, grouped
/// by the thousands and hundreds of its configuration ID as in `sdsscore`. The
/// observatory and the configuration ID are read from the file. The file is deleted once
/// the object in the bucket is confirmed to match it. Files that fail are kept and
/// retried, waiting longer after each failure.
///
/// The credentials are given with `--access-key` and `--secret-key` (or their environment
/// variables) or, if not given, read from `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`.
/// A session token for temporary credentials is read from `AWS_SESSION_TOKEN`.
///
/// With `--check`, tests the connection to the bucket and that the credentials can write
/// to it, and exits.
#[derive(Debug, Parser)]
#[command(version, about, long_about)]
pub struct Cli {
    /// Directory to watch.
    #[arg(
        short,
        long,
        env = "SDSS_CONFSUMMARY_S3_WATCHDOG_DIRECTORY",
        value_name = "PATH",
        required_unless_present = "check"
    )]
    pub directory: Option<PathBuf>,

    /// Bucket to upload the files to, as `s3://<bucket>[/<prefix>]`.
    #[arg(
        short,
        long,
        env = "SDSS_CONFSUMMARY_S3_WATCHDOG_BUCKET",
        value_name = "URL"
    )]
    pub bucket: BucketUrl,

    /// Access key of the credentials [default: $AWS_ACCESS_KEY_ID].
    #[arg(
        long,
        env = "SDSS_CONFSUMMARY_S3_WATCHDOG_ACCESS_KEY",
        value_name = "KEY",
        hide_env_values = true
    )]
    pub access_key: Option<String>,

    /// Secret key of the credentials [default: $AWS_SECRET_ACCESS_KEY]. Prefer the
    /// environment variable: a value given in the command line is visible to other users
    /// of the host.
    #[arg(
        long,
        env = "SDSS_CONFSUMMARY_S3_WATCHDOG_SECRET_KEY",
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
    #[arg(long, env = "SDSS_CONFSUMMARY_S3_WATCHDOG_PATH_STYLE")]
    pub path_style: bool,

    /// Seconds between polls of the directory.
    #[arg(
        long,
        env = "SDSS_CONFSUMMARY_S3_WATCHDOG_INTERVAL",
        value_name = "SECONDS",
        default_value_t = 5,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    pub interval: u64,

    /// Seconds since a file was last modified before it is uploaded.
    #[arg(
        long,
        env = "SDSS_CONFSUMMARY_S3_WATCHDOG_MIN_AGE",
        value_name = "SECONDS",
        default_value_t = 2
    )]
    pub min_age: u64,

    /// Timeout of each request to S3, in seconds.
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = 60,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    pub timeout: u64,

    /// Process the files in the directory once and exit, with an error if any failed.
    #[arg(long, conflicts_with = "check")]
    pub once: bool,

    /// Test the connection to the bucket and that the credentials can write to it, and
    /// exit. Uploads a small object, `.sdss-confsummary-s3-watchdog-check` under the
    /// prefix, checks it as the files are checked, and tries to delete it (if it can't be
    /// deleted, it is left in the bucket with a warning). The directory is not needed.
    #[arg(long)]
    pub check: bool,

    /// Log debug messages.
    #[arg(long)]
    pub debug: bool,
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
            "sdss-confsummary-s3-watchdog",
            "-d",
            "/data/staging",
            "-b",
            "s3://bucket/prefix",
            "--endpoint-url",
            "https://s3.example.org",
            "--once",
        ])
        .unwrap();
        assert_eq!(
            cli.directory,
            Some(PathBuf::from("/data/staging"))
        );
        assert_eq!(cli.bucket.prefix, "prefix");
        assert!(cli.endpoint_url.is_some());
        assert!(cli.once);
        assert!(
            Cli::try_parse_from([
                "sdss-confsummary-s3-watchdog",
                "-d",
                "/data",
                "-b",
                "bucket",
            ])
            .is_err()
        );
        // The directory is only optional with --check.
        let cli = Cli::try_parse_from(["sdss-confsummary-s3-watchdog", "-b", "s3://b", "--check"])
            .unwrap();
        assert!(cli.check && cli.directory.is_none());
        assert!(Cli::try_parse_from(["sdss-confsummary-s3-watchdog", "-b", "s3://b"]).is_err());
    }
}
