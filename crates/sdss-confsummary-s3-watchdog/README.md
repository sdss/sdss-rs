# sdss-confsummary-s3-watchdog

Watches a directory for Parquet `confSummary` files and moves them to an S3 bucket. It is meant to run as a daemon, as a systemd service, next to `jaeger`, which writes each Parquet `confSummary` file to a staging directory instead of interacting with S3 itself (see [sdss/issue-tracking#70](https://github.com/sdss/issue-tracking/issues/70)).

## How it works

- The directory is polled at a fixed interval (`--interval`, 5 seconds by default) instead of being watched with inotify, which does not report changes made by other hosts on NFS.
- Every file named `confSummary*.parquet` is processed once it has not been modified for `--min-age` seconds (2 by default). Hidden files, like the temporary files that `jaeger` writes before renaming them into place, are ignored.
- The observatory and the configuration ID are read from the `observatory` and `configuration_id` columns of the file. The file is uploaded to `<prefix>/summary_files/<observatory>/<NNN>XXX/<NNNN>XX/<file name>`, grouped by the thousands and hundreds of its configuration ID as in `sdsscore`. For example, `confSummaryF-12345.parquet` from APO goes to `summary_files/apo/012XXX/0123XX/confSummaryF-12345.parquet`. An existing object is overwritten.
- The upload sends the MD5 and SHA-256 of the file, so S3 rejects it if the data is corrupted on the way. The object is then checked to have the size of the file and an ETag equal to its MD5, and only then the file is deleted. If the file was replaced while it was being uploaded (for example, because the configuration was written again), it is kept and uploaded again.
- A file that fails (it is not a valid `confSummary` file, the configuration ID in its name does not match the one in the file, or the upload fails) is kept, and tried again after the interval, doubling the wait after each failure up to 15 minutes. Errors are logged to standard error.
- `SIGINT` or `SIGTERM` stop the watchdog after the file being processed. A file interrupted before it is deleted is uploaded again on the next start.

The ETag of an object is not its MD5 if the bucket encrypts the objects with KMS keys (SSE-KMS). The check then always fails and the files are never deleted, so SSE-KMS is not supported.

## Usage

```console
sdss-confsummary-s3-watchdog --directory /data/staging/confsummary --bucket s3://<bucket>[/<prefix>]
```

All the options can also be set with environment variables:

| Option | Environment variable | Description |
| --- | --- | --- |
| `-d`, `--directory` | `SDSS_CONFSUMMARY_S3_WATCHDOG_DIRECTORY` | Directory to watch. Not needed with `--check`. |
| `-b`, `--bucket` | `SDSS_CONFSUMMARY_S3_WATCHDOG_BUCKET` | Bucket, and optionally a prefix for the keys, as `s3://<bucket>[/<prefix>]`. |
| `--access-key` | `SDSS_CONFSUMMARY_S3_WATCHDOG_ACCESS_KEY` | Access key of the credentials. Defaults to `AWS_ACCESS_KEY_ID`. |
| `--secret-key` | `SDSS_CONFSUMMARY_S3_WATCHDOG_SECRET_KEY` | Secret key of the credentials. Defaults to `AWS_SECRET_ACCESS_KEY`. Prefer the environment variable: a value given in the command line is visible to other users of the host. |
| `--endpoint-url` | `AWS_ENDPOINT_URL` | URL of an S3-compatible service other than AWS, as `https://<host>[:<port>]`. Defaults to the AWS endpoint of the region. |
| `--region` | `AWS_REGION` | Region of the bucket. Defaults to `us-east-1`. |
| `--path-style` | `SDSS_CONFSUMMARY_S3_WATCHDOG_PATH_STYLE` | Address objects as `<endpoint>/<bucket>/<key>` instead of `<bucket>.<endpoint>/<key>`. Often needed by S3-compatible services. |
| `--interval` | `SDSS_CONFSUMMARY_S3_WATCHDOG_INTERVAL` | Seconds between polls of the directory. Defaults to 5. |
| `--min-age` | `SDSS_CONFSUMMARY_S3_WATCHDOG_MIN_AGE` | Seconds since a file was last modified before it is uploaded. Defaults to 2. |
| `--timeout` | | Timeout of each request to S3, in seconds. Defaults to 60. |
| `--once` | | Process the files in the directory once and exit, with an error if any failed. Useful to run it as a cron job instead of a daemon. |
| `--check` | | Test the connection to the bucket and that the credentials can write to it, and exit (see below). |
| `--debug` | | Log debug messages. |

If `--access-key` and `--secret-key` are not given, the credentials are read from `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`. A session token for temporary credentials is read from `AWS_SESSION_TOKEN`. The credentials only need permission to put and get objects in the bucket (`s3:PutObject` and `s3:GetObject`).

## Checking the connection

`--check` tests the connection to the bucket and that the credentials can write to it, without watching the directory, for example before enabling the service:

```console
sdss-confsummary-s3-watchdog --bucket s3://<bucket>[/<prefix>] --check
```

It uploads a small object, `.sdss-confsummary-s3-watchdog-check` under the prefix, checks it as the `confSummary` files are checked, and deletes it. It fails if the object cannot be uploaded or does not match. If the credentials cannot delete objects, which the watchdog does not need, the object is left in the bucket with a warning; it is overwritten by the next check.

## Running as a systemd service

Put the configuration and the credentials in an environment file readable only by the user that runs the service, for example `/etc/sdss-confsummary-s3-watchdog.env`:

```sh
SDSS_CONFSUMMARY_S3_WATCHDOG_DIRECTORY=/data/staging/confsummary
SDSS_CONFSUMMARY_S3_WATCHDOG_BUCKET=s3://<bucket>
SDSS_CONFSUMMARY_S3_WATCHDOG_ACCESS_KEY=<access key>
SDSS_CONFSUMMARY_S3_WATCHDOG_SECRET_KEY=<secret key>
```

and create the unit `/etc/systemd/system/sdss-confsummary-s3-watchdog.service`:

```ini
[Unit]
Description=Move the Parquet confSummary files to S3
Wants=network-online.target
After=network-online.target remote-fs.target

[Service]
User=<user>
EnvironmentFile=/etc/sdss-confsummary-s3-watchdog.env
ExecStart=/path/to/sdss-confsummary-s3-watchdog
Restart=always
RestartSec=30

[Install]
WantedBy=multi-user.target
```

Check the configuration with `sdss-confsummary-s3-watchdog --check`, after loading the environment file (for example with `set -a; source /etc/sdss-confsummary-s3-watchdog.env; set +a`). Then enable and start it with `systemctl enable --now sdss-confsummary-s3-watchdog`, and follow its log with `journalctl -u sdss-confsummary-s3-watchdog -f`. The user must be able to delete files in the staging directory.
