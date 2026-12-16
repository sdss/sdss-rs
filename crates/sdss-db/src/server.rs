//! Connection to a PostgreSQL server.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use anyhow::Context;
use native_tls::TlsConnector;
use postgres::config::Host;
use postgres::{Client, Config};
use postgres_native_tls::MakeTlsConnector;

use crate::pgpass;

const DEFAULT_PORT: u16 = 5432;

/// A parsed connection URI for a database server.
#[derive(Clone)]
pub struct Server {
    /// Short descriptive name of the server, e.g. `operations`. Used in messages.
    pub name: String,
    config: Config,
}

impl Server {
    /// Parses a libpq-style URI or key/value connection string.
    ///
    /// The user defaults to `$PGUSER` or `$USER`, the database to the user name, and
    /// the password, if not part of the URI, is read from the password file.
    pub fn new(
        name: impl Into<String>,
        uri: &str,
        connect_timeout: Duration,
    ) -> anyhow::Result<Self> {
        let name = name.into();
        let mut config = Config::from_str(uri)
            .with_context(|| format!("invalid connection URI for the {name} server"))?;

        if config.get_user().is_none() {
            let user = std::env::var("PGUSER")
                .or_else(|_| std::env::var("USER"))
                .with_context(|| format!("no user in the {name} URI and $USER is not set"))?;
            config.user(&user);
        }
        if config.get_dbname().is_none() {
            let user = config.get_user().unwrap_or_default().to_owned();
            config.dbname(&user);
        }
        if config.get_hosts().is_empty() {
            config.host("localhost");
        }
        config.connect_timeout(connect_timeout);
        if let Some(app) = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.file_stem().map(|s| s.to_string_lossy().into_owned()))
        {
            config.application_name(&app);
        }

        let mut server = Self { name, config };
        if server.config.get_password().is_none() {
            let password = pgpass::lookup(
                &server.host(),
                server.port(),
                server.dbname(),
                server.user(),
            );
            match password {
                Some(password) => {
                    log::debug!("Using password from password file for {server}.");
                    server.config.password(password);
                }
                None => log::debug!("No password found for {server}."),
            }
        }

        Ok(server)
    }

    /// Host name, as used for display and password file lookups. Unix sockets are
    /// reported as `localhost`, like libpq does.
    pub fn host(&self) -> String {
        match self.config.get_hosts().first() {
            Some(Host::Tcp(host)) => host.clone(),
            #[cfg(unix)]
            Some(Host::Unix(_)) => "localhost".to_owned(),
            None => "localhost".to_owned(),
        }
    }

    pub fn port(&self) -> u16 {
        self.config
            .get_ports()
            .first()
            .copied()
            .unwrap_or(DEFAULT_PORT)
    }

    pub fn dbname(&self) -> &str {
        self.config.get_dbname().unwrap_or_default()
    }

    pub fn user(&self) -> &str {
        self.config.get_user().unwrap_or_default()
    }

    /// Opens a new connection.
    ///
    /// TLS is negotiated according to `sslmode` (default `prefer`). As in libpq for the
    /// `prefer` and `require` modes, the server certificate is not verified.
    pub fn connect(&self) -> anyhow::Result<Client> {
        log::debug!("Connecting to {self}.");
        let connector = TlsConnector::builder()
            .danger_accept_invalid_certs(true)
            .danger_accept_invalid_hostnames(true)
            .build()
            .context("failed to create the TLS connector")?;
        self.config
            .connect(MakeTlsConnector::new(connector))
            .with_context(|| format!("failed to connect to {self}"))
    }
}

/// Formats the server without its password.
impl fmt::Display for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} server ({}@{}:{}/{})",
            self.name,
            self.user(),
            self.host(),
            self.port(),
            self.dbname()
        )
    }
}

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_uri() {
        let server = Server::new(
            "operations",
            "postgresql://sdss_user:pw@operations.sdss.org:5433/sdss6db",
            Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!(server.host(), "operations.sdss.org");
        assert_eq!(server.port(), 5433);
        assert_eq!(server.dbname(), "sdss6db");
        assert_eq!(server.user(), "sdss_user");
        assert!(!server.to_string().contains("pw"));
    }

    #[test]
    fn dbname_defaults_to_user() {
        let server = Server::new(
            "x",
            "postgresql://alice:pw@db",
            Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!(server.dbname(), "alice");
        assert_eq!(server.port(), DEFAULT_PORT);
    }
}
