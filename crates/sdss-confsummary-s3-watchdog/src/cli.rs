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
/// The credentials are read from the `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` and,
/// optionally, `AWS_SESSION_TOKEN` environment variables.
#[derive(Debug, Parser)]
#[command(version, about, long_about)]
pub struct Cli {
    /// Directory to watch.
    #[arg(
        short,
        long,
        env = "SDSS_CONFSUMMARY_S3_WATCHDOG_DIRECTORY",
        value_name = "PATH"
    )]
    pub directory: PathBuf,

    /// Bucket to upload the files to, as `s3://<bucket>[/<prefix>]`.
    #[arg(
        short,
        long,
        env = "SDSS_CONFSUMMARY_S3_WATCHDOG_BUCKET",
        value_name = "URL"
    )]
    pub bucket: BucketUrl,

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
    #[arg(long)]
    pub once: bool,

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
        assert_eq!(cli.directory, PathBuf::from("/data/staging"));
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
    }
}
