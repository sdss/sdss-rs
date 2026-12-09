//! Password lookup in a libpq password file (`~/.pgpass`).
//!
//! Follows the libpq rules: each line is `hostname:port:database:username:password`,
//! `*` matches anything, `\:` and `\\` escape a colon and a backslash, and the first
//! matching line wins. See <https://www.postgresql.org/docs/current/libpq-pgpass.html>.

use std::fs;
use std::path::PathBuf;

/// Returns the path of the password file: `$PGPASSFILE` or `~/.pgpass`.
pub fn default_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PGPASSFILE") {
        return Some(PathBuf::from(path));
    }
    std::env::home_dir().map(|home| home.join(".pgpass"))
}

/// Looks up the password for a connection in the default password file.
///
/// Returns `None` if the file does not exist, cannot be read, is accessible by group
/// or others (libpq ignores it in that case), or has no matching entry.
pub fn lookup(host: &str, port: u16, database: &str, user: &str) -> Option<String> {
    let path = default_path()?;
    let metadata = fs::metadata(&path).ok()?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            log::warn!(
                "Password file {} has group or world access; ignoring it. \
                 Permissions should be u=rw (0600) or less.",
                path.display()
            );
            return None;
        }
    }
    #[cfg(not(unix))]
    let _ = metadata;

    let contents = fs::read_to_string(&path).ok()?;
    find_password(&contents, host, port, database, user)
}

/// Finds the password for a connection in the contents of a password file.
pub fn find_password(
    contents: &str,
    host: &str,
    port: u16,
    database: &str,
    user: &str,
) -> Option<String> {
    let port = port.to_string();
    let wanted = [host, port.as_str(), database, user];

    contents
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(parse_line)
        .find(|fields| {
            fields[..4]
                .iter()
                .zip(wanted)
                .all(|(field, value)| field == "*" || field == value)
        })
        .map(|mut fields| fields.swap_remove(4))
}

/// Splits a line into its five fields, handling escapes. Returns `None` for lines with
/// fewer than five fields. As in libpq, colons in the password field need not be escaped.
fn parse_line(line: &str) -> Option<Vec<String>> {
    let mut fields = Vec::with_capacity(5);
    let mut current = String::new();
    let mut chars = line.chars();

    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            ':' if fields.len() < 4 => fields.push(std::mem::take(&mut current)),
            _ => current.push(c),
        }
    }

    if fields.len() < 4 {
        return None;
    }
    fields.push(current);
    Some(fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PGPASS: &str = "\
# comment
operations.sdss.org:5432:sdss6db:sdss_user:ops_secret
*:*:sdss6db:sdss_user:fallback
*:5433:*:admin:p\\:w\\\\d
*:*:*:other:with:colon
";

    #[test]
    fn exact_match_wins_over_later_wildcard() {
        let pw = find_password(
            PGPASS,
            "operations.sdss.org",
            5432,
            "sdss6db",
            "sdss_user",
        );
        assert_eq!(pw.as_deref(), Some("ops_secret"));
    }

    #[test]
    fn wildcard_match() {
        let pw = find_password(
            PGPASS,
            "pipelines.sdss.org",
            5432,
            "sdss6db",
            "sdss_user",
        );
        assert_eq!(pw.as_deref(), Some("fallback"));
    }

    #[test]
    fn escapes() {
        let pw = find_password(PGPASS, "localhost", 5433, "x", "admin");
        assert_eq!(pw.as_deref(), Some("p:w\\d"));
    }

    #[test]
    fn unescaped_colon_in_password() {
        let pw = find_password(PGPASS, "localhost", 5432, "x", "other");
        assert_eq!(pw.as_deref(), Some("with:colon"));
    }

    #[test]
    fn no_match() {
        assert_eq!(
            find_password(PGPASS, "localhost", 5432, "x", "nobody"),
            None
        );
    }
}
