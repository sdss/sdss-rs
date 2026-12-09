//! Rendering of the dashboard HTML.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context;
use minijinja::value::Serde;
use minijinja::{AutoEscape, Environment};
use serde::Serialize;

use crate::status::{FlowReport, Totals};

const TEMPLATE_NAME: &str = "replication_status.html.j2";
const TEMPLATE: &str = include_str!("../templates/replication_status.html.j2");

/// File name of the generated page inside the output directory.
pub const OUTPUT_FILE: &str = "index.html";

#[derive(Debug, Serialize)]
pub struct Report {
    pub checked_at: String,
    /// RFC 3339, read by the page's script to warn when the page is stale.
    pub checked_at_iso: String,
    /// Age after which the page shows a stale warning.
    pub stale_after_minutes: u64,
    pub version: &'static str,
    pub totals: Totals,
    pub flows: Vec<FlowReport>,
}

impl Report {
    pub fn new(flows: Vec<FlowReport>) -> Self {
        let mut totals = Totals::default();
        flows.iter().for_each(|flow| totals.merge(&flow.totals));
        let now = jiff::Timestamp::now();
        Self {
            checked_at: now.strftime("%Y-%m-%d %H:%M:%S UTC").to_string(),
            checked_at_iso: now.to_string(),
            stale_after_minutes: 60,
            version: env!("CARGO_PKG_VERSION"),
            totals,
            flows,
        }
    }

    /// Sets the age after which the page warns that it is stale.
    pub fn stale_after(mut self, minutes: u64) -> Self {
        self.stale_after_minutes = minutes;
        self
    }

    pub fn render(&self) -> anyhow::Result<String> {
        let mut env = Environment::new();
        env.set_auto_escape_callback(|_| AutoEscape::Html);
        env.add_template(TEMPLATE_NAME, TEMPLATE)?;
        env.get_template(TEMPLATE_NAME)?
            .render(Serde(self))
            .context("failed to render the template")
    }

    /// Renders the report and writes it to `<dir>/index.html`, creating the directory
    /// if needed. The file is replaced atomically so a web server never serves a
    /// partial page.
    pub fn write(&self, dir: &Path) -> anyhow::Result<PathBuf> {
        let html = self.render()?;
        fs::create_dir_all(dir).with_context(|| format!("failed to create {}", dir.display()))?;

        let path = dir.join(OUTPUT_FILE);
        let tmp = dir.join(format!(".{OUTPUT_FILE}.tmp"));
        fs::write(&tmp, html).with_context(|| format!("failed to write {}", tmp.display()))?;
        fs::rename(&tmp, &path).with_context(|| {
            format!(
                "failed to move {} to {}",
                tmp.display(),
                path.display()
            )
        })?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_render_as_not_populated() {
        let report = Report::new(vec![FlowReport::placeholder("A <b> → B")]);
        let html = report.render().unwrap();
        assert!(html.contains("Not populated yet"));
        assert!(
            html.contains("A &lt;b&gt; → B"),
            "titles must be escaped"
        );
    }

    #[test]
    fn populated_flow_renders() {
        use crate::status::{SchemaReport, Status, SubscriptionReport, TableReport};

        let mut flow = FlowReport::placeholder("Operations → Pipelines");
        flow.source = "operations".into();
        flow.target = "pipelines".into();
        flow.subscriptions.push(SubscriptionReport {
            name: "targetdb_sub".into(),
            enabled: true,
            connected: false,
            publications: vec!["targetdb_pub".into()],
            lag: "0 B behind".into(),
            apply_errors: Some(3),
            sync_errors: Some(0),
            new_apply_errors: 2,
            new_sync_errors: 0,
            slot_problem: Some("slot lost".into()),
            slot_level: Some("error"),
        });
        flow.schemas.push(SchemaReport {
            name: "targetdb".into(),
            summary: "1 table · 1 error".into(),
            tables: vec![TableReport {
                name: "carton".into(),
                source_rows: "1,000".into(),
                target_rows: "—".into(),
                difference: "—".into(),
                status: Status::Error,
                status_label: "Error",
                note: Some("Missing on pipelines".into()),
            }],
        });
        flow.totals.tables = 1;
        flow.totals.error = 1;

        let html = Report::new(vec![flow]).render().unwrap();
        assert!(html.contains("Rows on operations"));
        assert!(html.contains("badge-error"));
        assert!(html.contains("disconnected"));
        assert!(html.contains("2 new apply errors"));
        assert!(!html.contains("new sync error"));
        assert!(html.contains("errors since stats reset: 3 apply, 0 sync"));
        assert!(html.contains("stat has-error"));
        assert!(html.contains(r#"<span class="slot-error">slot lost</span>"#));
    }

    #[test]
    fn stale_check_script() {
        let html = Report::new(vec![]).stale_after(15).render().unwrap();
        assert!(html.contains("const staleAfterMinutes = 15;"));
        assert!(html.contains(r#"id="stale""#));
    }

    #[test]
    fn warnings_render() {
        let mut flow = FlowReport::placeholder("Operations → Pipelines");
        flow.warnings.push("slot unreserved".into());
        let html = Report::new(vec![flow]).render().unwrap();
        assert!(html.contains("alert-warning"));
        assert!(!html.contains("Not populated yet"));
    }

    #[test]
    fn errors_render() {
        let mut flow = FlowReport::placeholder("Operations → Pipelines");
        flow.errors.push("connection refused".into());
        let html = Report::new(vec![flow]).render().unwrap();
        assert!(html.contains("connection refused"));
        assert!(!html.contains("Not populated yet"));
    }
}
