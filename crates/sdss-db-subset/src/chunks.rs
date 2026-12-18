//! Splitting the copy into catalogid ranges.

use std::fmt;

use sdss_db::TableName;
use sdss_db::postgres::Client;

/// A half-open range of catalogids, `[start, end)`. A missing bound is unbounded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct CatalogidRange {
    pub start: Option<i64>,
    pub end: Option<i64>,
}

impl CatalogidRange {
    /// All catalogids.
    pub const ALL: Self = Self {
        start: None,
        end: None,
    };

    /// SQL condition restricting `column` to the range, or `None` if unbounded. The
    /// bounds are integers, so they are inlined (`COPY` doesn't take parameters).
    pub fn condition(&self, column: &str) -> Option<String> {
        let parts: Vec<String> = [
            self.start.map(|start| format!("{column} >= {start}")),
            self.end.map(|end| format!("{column} < {end}")),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!parts.is_empty()).then(|| parts.join(" AND "))
    }
}

impl fmt::Display for CatalogidRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.start, self.end) {
            (None, None) => write!(f, "all catalogids"),
            (Some(start), None) => write!(f, "catalogid >= {start}"),
            (None, Some(end)) => write!(f, "catalogid < {end}"),
            (Some(start), Some(end)) => write!(f, "{start} <= catalogid < {end}"),
        }
    }
}

/// Splits the catalogids of the target table into ranges of `size` distinct catalogids
/// each. The first and last ranges are open, so catalogids added to the target table
/// after this is computed are still copied. With `size == 0`, returns a single range.
pub fn catalogid_ranges(
    client: &mut Client,
    target_table: &TableName,
    size: u64,
) -> Result<Vec<CatalogidRange>, sdss_db::postgres::Error> {
    if size == 0 {
        return Ok(vec![CatalogidRange::ALL]);
    }
    let size = i64::try_from(size).unwrap_or(i64::MAX);
    let rows = client.query(
        &format!(
            "SELECT catalogid FROM (
                 SELECT catalogid, row_number() OVER (ORDER BY catalogid) AS n
                 FROM (SELECT DISTINCT catalogid FROM {} WHERE catalogid IS NOT NULL) AS d
             ) AS numbered
             WHERE (n - 1) % $1 = 0
             ORDER BY catalogid",
            target_table.quoted()
        ),
        &[&size],
    )?;
    let starts: Vec<i64> = rows.iter().map(|row| row.get(0)).collect();
    Ok(ranges_from_starts(&starts))
}

/// Builds contiguous ranges from the sorted first catalogid of each chunk. The first
/// range has no lower bound and the last no upper bound.
fn ranges_from_starts(starts: &[i64]) -> Vec<CatalogidRange> {
    if starts.len() <= 1 {
        return vec![CatalogidRange::ALL];
    }
    (0..starts.len())
        .map(|i| CatalogidRange {
            start: (i > 0).then(|| starts[i]),
            end: starts.get(i + 1).copied(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(ranges_from_starts(&[]), [CatalogidRange::ALL]);
        assert_eq!(ranges_from_starts(&[5]), [CatalogidRange::ALL]);
        assert_eq!(
            ranges_from_starts(&[5, 10, 20]),
            [
                CatalogidRange {
                    start: None,
                    end: Some(10)
                },
                CatalogidRange {
                    start: Some(10),
                    end: Some(20)
                },
                CatalogidRange {
                    start: Some(20),
                    end: None
                },
            ]
        );
    }

    #[test]
    fn condition() {
        assert_eq!(CatalogidRange::ALL.condition("t.catalogid"), None);
        let range = CatalogidRange {
            start: Some(10),
            end: Some(20),
        };
        assert_eq!(
            range.condition("t.catalogid").as_deref(),
            Some("t.catalogid >= 10 AND t.catalogid < 20")
        );
        assert_eq!(range.to_string(), "10 <= catalogid < 20");
    }
}
