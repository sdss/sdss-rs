//! Plain-text tables for the terminal.

use std::fmt;

/// Maximum number of rows shown by [`Table::truncated`].
pub const MAX_ROWS: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

#[derive(Debug, Clone)]
enum Line {
    Row(Vec<String>),
    Separator,
}

/// A table with a title, a header and rows, optionally split in sections.
#[derive(Debug, Clone)]
pub struct Table {
    title: String,
    columns: Vec<(String, Align)>,
    lines: Vec<Line>,
    caption: Option<String>,
}

impl Table {
    /// A table with left-aligned columns.
    pub fn new(title: impl Into<String>, columns: &[&str]) -> Self {
        Self {
            title: title.into(),
            columns: columns
                .iter()
                .map(|name| ((*name).to_owned(), Align::Left))
                .collect(),
            lines: Vec::new(),
            caption: None,
        }
    }

    /// Right-aligns the columns whose name starts with `n_` (counts).
    pub fn align_counts(mut self) -> Self {
        for (name, align) in &mut self.columns {
            if name.starts_with("n_") {
                *align = Align::Right;
            }
        }
        self
    }

    pub fn add_row(&mut self, row: Vec<String>) {
        debug_assert_eq!(row.len(), self.columns.len());
        self.lines.push(Line::Row(row));
    }

    /// Ends the current section with a horizontal rule.
    pub fn end_section(&mut self) {
        self.lines.push(Line::Separator);
    }

    pub fn len(&self) -> usize {
        self.lines
            .iter()
            .filter(|line| matches!(line, Line::Row(_)))
            .count()
    }

    /// Keeps the first [`MAX_ROWS`] rows, with a caption saying how many there were.
    pub fn truncated(mut self) -> Self {
        let total = self.len();
        if total > MAX_ROWS {
            self.lines.retain(|line| matches!(line, Line::Row(_)));
            self.lines.truncate(MAX_ROWS);
            self.caption = Some(format!("Showing {MAX_ROWS} of {total} rows."));
        }
        self
    }
}

impl fmt::Display for Table {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut widths: Vec<usize> = self
            .columns
            .iter()
            .map(|(name, _)| name.chars().count())
            .collect();
        for line in &self.lines {
            if let Line::Row(row) = line {
                for (width, cell) in widths.iter_mut().zip(row) {
                    *width = (*width).max(cell.chars().count());
                }
            }
        }
        let rule: String = widths
            .iter()
            .map(|width| "-".repeat(*width))
            .collect::<Vec<_>>()
            .join("-+-");

        let write_row = |f: &mut fmt::Formatter<'_>, cells: &mut dyn Iterator<Item = &str>| {
            let cells: Vec<String> = cells
                .zip(&widths)
                .zip(&self.columns)
                .map(|((cell, &width), (_, align))| match align {
                    Align::Left => format!("{cell:<width$}"),
                    Align::Right => format!("{cell:>width$}"),
                })
                .collect();
            writeln!(f, "{}", cells.join(" | ").trim_end())
        };

        writeln!(f, "{}", self.title)?;
        write_row(
            f,
            &mut self.columns.iter().map(|(name, _)| name.as_str()),
        )?;
        writeln!(f, "{rule}")?;
        for (i, line) in self.lines.iter().enumerate() {
            match line {
                Line::Row(row) => write_row(f, &mut row.iter().map(String::as_str))?,
                // A trailing separator is not drawn.
                Line::Separator if i + 1 < self.lines.len() => writeln!(f, "{rule}")?,
                Line::Separator => {}
            }
        }
        if let Some(caption) = &self.caption {
            writeln!(f, "{caption}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render() {
        let mut table = Table::new("Title", &["name", "n_x"]).align_counts();
        table.add_row(vec!["a".into(), "1".into()]);
        table.end_section();
        table.add_row(vec!["long".into(), "100".into()]);
        table.end_section();
        assert_eq!(
            table.to_string(),
            "Title\n\
             name | n_x\n\
             -----+----\n\
             a    |   1\n\
             -----+----\n\
             long | 100\n"
        );
    }

    #[test]
    fn truncate() {
        let mut table = Table::new("T", &["x"]);
        for i in 0..MAX_ROWS + 5 {
            table.add_row(vec![i.to_string()]);
        }
        let table = table.truncated();
        assert_eq!(table.len(), MAX_ROWS);
        assert!(table.to_string().ends_with(&format!(
            "Showing {MAX_ROWS} of {} rows.\n",
            MAX_ROWS + 5
        )));
    }
}
