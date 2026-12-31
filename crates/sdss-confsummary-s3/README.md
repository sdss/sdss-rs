# sdss-confsummary-s3

Moves the Parquet `confSummary` files to an S3 bucket, and syncs the bucket to a local directory. It has three commands:

- `watch` watches a directory for Parquet `confSummary` files and moves them to the bucket. It is meant to run as a daemon, as a systemd service, next to `jaeger`, which writes each Parquet `confSummary` file to a staging directory instead of interacting with S3 itself.
- `sync` copies the contents of the bucket to a local directory, downloading only the objects that are new or have changed since the last sync, like `aws s3 sync`. It is meant to run periodically, for example as a cron job, on hosts that need a local copy of the files.
- `check` tests the connection to the bucket and that the credentials can write to it.

## Connecting to the bucket

All the commands take these options, which can also be set with environment variables:

| Option | Environment variable | Description |
| --- | --- | --- |
| `-b`, `--bucket` | `SDSS_CONFSUMMARY_S3_BUCKET` | Bucket, and optionally a prefix for the keys, as `s3://<bucket>[/<prefix>]`. |
| `--access-key` | `SDSS_CONFSUMMARY_S3_ACCESS_KEY` | Access key of the credentials. Defaults to `AWS_ACCESS_KEY_ID`. |
| `--secret-key` | `SDSS_CONFSUMMARY_S3_SECRET_KEY` | Secret key of the credentials. Defaults to `AWS_SECRET_ACCESS_KEY`. Prefer the environment variable: a value given in the command line is visible to other users of the host. |
| `--endpoint-url` | `AWS_ENDPOINT_URL` | URL of an S3-compatible service other than AWS, as `https://<host>[:<port>]`. Defaults to the AWS endpoint of the region. |
| `--region` | `AWS_REGION` | Region of the bucket. Defaults to `us-east-1`. |
| `--path-style` | `SDSS_CONFSUMMARY_S3_PATH_STYLE` | Address objects as `<endpoint>/<bucket>/<key>` instead of `<bucket>.<endpoint>/<key>`. Often needed by S3-compatible services. |
| `--timeout` | | Timeout of each request to S3, including the transfer of the object, in seconds. Defaults to 60. |
| `--debug` | | Log debug messages. |

If `--access-key` and `--secret-key` are not given, the credentials are read from `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`. A session token for temporary credentials is read from `AWS_SESSION_TOKEN`.

The ETag of an object is not its MD5 if the bucket encrypts the objects with KMS keys (SSE-KMS). The checks of `watch` and `sync` then always fail, so SSE-KMS is not supported.

## Moving the files to the bucket

```console
sdss-confsummary-s3 watch --directory /data/staging/confsummary --bucket s3://<bucket>[/<prefix>]
```

- The directory is polled at a fixed interval (`--interval`, 5 seconds by default) instead of being watched with inotify, which does not report changes made by other hosts on NFS.
- Every file named `confSummary*.parquet` is processed once it has not been modified for `--min-age` seconds (2 by default). Hidden files, like the temporary files that `jaeger` writes before renaming them into place, are ignored.
- The observatory and the configuration ID are read from the `observatory` and `configuration_id` columns of the file. The file is uploaded to `<prefix>/summary_files/<observatory>/<NNN>XXX/<NNNN>XX/<file name>`, grouped by the thousands and hundreds of its configuration ID as in `sdsscore`. For example, `confSummaryF-12345.parquet` from APO goes to `summary_files/apo/012XXX/0123XX/confSummaryF-12345.parquet`. An existing object is overwritten.
- The upload sends the MD5 and SHA-256 of the file, so S3 rejects it if the data is corrupted on the way. The object is then checked to have the size of the file and an ETag equal to its MD5, and only then the file is deleted. If the file was replaced while it was being uploaded (for example, because the configuration was written again), it is kept and uploaded again.
- With `--local-copy`, each file is also copied to a local directory after the object in the bucket is checked and before the staged file is deleted. The copy has the same path as in the bucket, without the prefix (for example, `<local copy>/summary_files/apo/012XXX/0123XX/confSummaryF-12345.parquet`), and replaces any existing one. The directory is not created if it does not exist. This is meant as a fallback in case there are problems with the bucket, and it may be less complete than the bucket: a copy that fails, or that takes more than 30 seconds, is logged as an error but not retried, and the staged file is still deleted. Problems with the local directory, including that it does not exist, never keep the files from being moved to the bucket. Files that were already in the bucket are not copied.
- Up to `--jobs` files (8 by default) are processed at a time. The local copies, if any, are made one at a time.
- A file that fails (it is not a valid `confSummary` file, the configuration ID in its name does not match the one in the file, or the upload fails) is kept, and tried again after the interval, doubling the wait after each failure up to 15 minutes. Errors are logged to standard error.
- `SIGINT` or `SIGTERM` stop `watch` after the files being processed. A file interrupted before it is deleted is uploaded again on the next start.

The credentials only need permission to put and get objects in the bucket (`s3:PutObject` and `s3:GetObject`). Besides the options to connect to the bucket, `watch` takes:

| Option | Environment variable | Description |
| --- | --- | --- |
| `-d`, `--directory` | `SDSS_CONFSUMMARY_S3_WATCH_DIRECTORY` | Directory to watch. |
| `--interval` | `SDSS_CONFSUMMARY_S3_WATCH_INTERVAL` | Seconds between polls of the directory. Defaults to 5. |
| `--min-age` | `SDSS_CONFSUMMARY_S3_WATCH_MIN_AGE` | Seconds since a file was last modified before it is uploaded. Defaults to 2. |
| `-j`, `--jobs` | `SDSS_CONFSUMMARY_S3_WATCH_JOBS` | Number of files uploaded at a time, from 1 to 64. Defaults to 8. |
| `--local-copy` | `SDSS_CONFSUMMARY_S3_WATCH_LOCAL_COPY` | Existing local directory where each file is also copied after it is uploaded. By default no local copy is kept. |
| `--once` | | Process the files in the directory once and exit, with an error if any failed. Useful to run it as a cron job instead of a daemon. |

### Running as a systemd service

Put the configuration and the credentials in an environment file readable only by the user that runs the service, for example `/etc/sdss-confsummary-s3.env`:

```sh
SDSS_CONFSUMMARY_S3_WATCH_DIRECTORY=/data/staging/confsummary
SDSS_CONFSUMMARY_S3_BUCKET=s3://<bucket>
SDSS_CONFSUMMARY_S3_ACCESS_KEY=<access key>
SDSS_CONFSUMMARY_S3_SECRET_KEY=<secret key>
```

and create the unit `/etc/systemd/system/sdss-confsummary-s3.service`:

```ini
[Unit]
Description=Move the Parquet confSummary files to S3
Wants=network-online.target
After=network-online.target remote-fs.target

[Service]
User=<user>
EnvironmentFile=/etc/sdss-confsummary-s3.env
ExecStart=/path/to/sdss-confsummary-s3 watch
Restart=always
RestartSec=30

[Install]
WantedBy=multi-user.target
```

Check the configuration with `sdss-confsummary-s3 check` (see below), after loading the environment file (for example with `set -a; source /etc/sdss-confsummary-s3.env; set +a`). Then enable and start it with `systemctl enable --now sdss-confsummary-s3`, and follow its log with `journalctl -u sdss-confsummary-s3 -f`. The user must be able to delete files in the staging directory.

## Syncing the bucket to a local directory

```console
sdss-confsummary-s3 sync --bucket s3://<bucket>[/<prefix>] --directory /data/sdsscore
```

- Every object under the prefix is copied to the path of its key relative to the prefix. For example, with `--bucket s3://<bucket>/sdsscore`, the object `sdsscore/summary_files/apo/012XXX/0123XX/confSummaryF-12345.parquet` is copied to `/data/sdsscore/summary_files/apo/012XXX/0123XX/confSummaryF-12345.parquet`. The directory and its subdirectories are created as needed.
- The objects are downloaded while the bucket is still being listed, so the first downloads start right away even if the bucket is large.
- The modification time of each copy is set to the time the object was last modified. An object is skipped if its copy exists and has the same size and modification time (to the second), so only the objects that are new or have changed since the last sync are downloaded. A copy whose modification time has changed, for example because it was edited, is downloaded again.
- Each object is downloaded to a hidden temporary file next to its copy, checked to have the size of the object and, unless it was uploaded in parts, an MD5 equal to its ETag, and only then moved into place, so a copy is never left incomplete.
- Files in the directory that are not in the bucket are left alone, and nothing is deleted. Directory markers (keys ending in `/`), the object written by `check`, and keys that cannot be mapped to a path inside the directory (for example, with `..` components) are skipped.
- An object that fails is logged and the sync continues with the rest. The command exits with an error if any object failed; it is downloaded again by the next sync. If the listing fails, the objects already listed are still downloaded and the command exits with an error.
- `SIGINT` or `SIGTERM` stop the sync after the objects being downloaded.

The credentials only need permission to list the bucket and get its objects (`s3:ListBucket` and `s3:GetObject`). Besides the options to connect to the bucket, `sync` takes:

| Option | Environment variable | Description |
| --- | --- | --- |
| `-d`, `--directory` | `SDSS_CONFSUMMARY_S3_SYNC_DIRECTORY` | Directory to copy the objects to. |
| `-j`, `--jobs` | `SDSS_CONFSUMMARY_S3_SYNC_JOBS` | Number of objects downloaded at a time, from 1 to 64. Defaults to 8. |

To keep the copy up to date, run it periodically. For example, put the configuration and the credentials in an environment file readable only by the user that runs it, `/etc/sdss-confsummary-s3-sync.env`:

```sh
SDSS_CONFSUMMARY_S3_SYNC_DIRECTORY=/data/sdsscore
SDSS_CONFSUMMARY_S3_BUCKET=s3://<bucket>/sdsscore
SDSS_CONFSUMMARY_S3_ACCESS_KEY=<access key>
SDSS_CONFSUMMARY_S3_SECRET_KEY=<secret key>
```

and sync every ten minutes with a cron job:

```sh
*/10 * * * * set -a; . /etc/sdss-confsummary-s3-sync.env; /path/to/sdss-confsummary-s3 sync
```

## Checking the connection

`check` tests the connection to the bucket and that the credentials can write to it, for example before enabling the `watch` service:

```console
sdss-confsummary-s3 check --bucket s3://<bucket>[/<prefix>]
```

It uploads a small object, `.sdss-confsummary-s3-check` under the prefix, checks it as `watch` checks the files, and deletes it. It fails if the object cannot be uploaded or does not match. If the credentials cannot delete objects, which `watch` does not need, the object is left in the bucket with a warning; it is overwritten by the next check, and skipped by `sync`.
