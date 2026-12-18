//! Record of the chunks already copied, so that a new run can skip them (`--progress`).
//!
//! The file has one line for each chunk committed on the destination, with tab-separated
//! fields: the table (`schema.name`), the first catalogid of the chunk and the catalogid
//! after its last one (`-` if unbounded), and the rows copied and inserted. Only the first
//! three are read back. Empty lines and lines starting with `#` are ignored.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use sdss_db::TableName;

use crate::chunks::CatalogidRange;
use crate::copy::Stats;

const HEADER: &str = "# sdss-db-subset progress: table, first catalogid, end catalogid \
                      (exclusive; - if unbounded), rows copied, rows inserted\n";

/// The chunks already copied, read from a progress file, to which the chunks copied by
/// this run are appended.
pub struct Progress {
    path: PathBuf,
    file: File,
    done: HashSet<(String, CatalogidRange)>,
}

impl Progress {
    /// Reads the chunks recorded in `path`, if it exists, and opens it to append to it.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let mut done = HashSet::new();
        let exists = path.exists();
        if exists {
            let file =
                File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
            for (i, line) in BufReader::new(file).lines().enumerate() {
                let line = line.with_context(|| format!("failed to read {}", path.display()))?;
                if let Some(chunk) = parse_line(&line)
                    .with_context(|| format!("{}, line {}", path.display(), i + 1))?
                {
                    done.insert(chunk);
                }
            }
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .with_context(|| format!("failed to open {} to write to it", path.display()))?;
        if !exists {
            file.write_all(HEADER.as_bytes())
                .with_context(|| format!("failed to write to {}", path.display()))?;
        }
        Ok(Self {
            path: path.to_owned(),
            file,
            done,
        })
    }

    /// Whether the chunk `range` of `table` was already copied.
    pub fn is_done(&self, table: &TableName, range: &CatalogidRange) -> bool {
        self.done.contains(&(table.to_string(), *range))
    }

    /// Records that the chunk `range` of `table` was copied and committed.
    pub fn record(
        &mut self,
        table: &TableName,
        range: &CatalogidRange,
        stats: &Stats,
    ) -> anyhow::Result<()> {
        let bound = |bound: Option<i64>| bound.map_or("-".to_owned(), |b| b.to_string());
        let line = format!(
            "{table}\t{}\t{}\t{}\t{}\n",
            bound(range.start),
            bound(range.end),
            stats.copied,
            stats.inserted
        );
        self.file
            .write_all(line.as_bytes())
            .and_then(|()| self.file.sync_data())
            .with_context(|| format!("failed to write to {}", self.path.display()))?;
        self.done.insert((table.to_string(), *range));
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Parses a line of the file: `None` for empty lines and comments.
fn parse_line(line: &str) -> anyhow::Result<Option<(String, CatalogidRange)>> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return Ok(None);
    }
    let fields: Vec<&str> = line.split('\t').collect();
    let [table, start, end, ..] = fields[..] else {
        bail!("expected at least 3 tab-separated fields: table, start, end");
    };
    let bound = |field: &str| -> anyhow::Result<Option<i64>> {
        match field {
            "-" => Ok(None),
            _ => field
                .parse()
                .map(Some)
                .with_context(|| format!("invalid catalogid: {field:?}")),
        }
    };
    Ok(Some((
        table.to_owned(),
        CatalogidRange {
            start: bound(start)?,
            end: bound(end)?,
        },
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse() {
        assert_eq!(parse_line("").unwrap(), None);
        assert_eq!(parse_line("# comment").unwrap(), None);
        assert_eq!(
            parse_line("catalogdb.catalog\t-\t20\t5\t3").unwrap(),
            Some((
                "catalogdb.catalog".to_owned(),
                CatalogidRange {
                    start: None,
                    end: Some(20)
                }
            ))
        );
        assert!(parse_line("catalogdb.catalog\t10").is_err());
        assert!(parse_line("catalogdb.catalog\tx\t20").is_err());
    }

    #[test]
    fn record_and_reopen() {
        let dir = std::env::temp_dir().join(format!(
            "sdss-db-subset-progress-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("progress.tsv");
        let _ = std::fs::remove_file(&path);

        let table = TableName::new("catalogdb", "catalog");
        let other = TableName::new("catalogdb", "allwise");
        let first = CatalogidRange {
            start: None,
            end: Some(10),
        };
        let last = CatalogidRange {
            start: Some(10),
            end: None,
        };

        let mut progress = Progress::open(&path).unwrap();
        assert!(!progress.is_done(&table, &first));
        progress.record(&table, &first, &Stats::default()).unwrap();
        assert!(progress.is_done(&table, &first));
        drop(progress);

        let mut progress = Progress::open(&path).unwrap();
        assert!(progress.is_done(&table, &first));
        assert!(!progress.is_done(&table, &last));
        assert!(!progress.is_done(&other, &first));
        progress
            .record(&other, &CatalogidRange::ALL, &Stats::default())
            .unwrap();
        drop(progress);

        let contents = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            contents,
            format!("{HEADER}catalogdb.catalog\t-\t10\t0\t0\ncatalogdb.allwise\t-\t-\t0\t0\n")
        );
        let progress = Progress::open(&path).unwrap();
        assert!(progress.is_done(&other, &CatalogidRange::ALL));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
