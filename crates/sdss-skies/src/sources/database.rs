//! Catalogue sources from a PostgreSQL database with the `q3c` extension.

use std::sync::Mutex;

use anyhow::{Context, bail};
use sdss_db::Server;
use sdss_db::postgres::Client;

use super::{Cone, SourceReader};
use crate::catalogue::Rows;
use crate::config::{Catalogue, Location};

/// Reads catalogues from a database, with a pool of connections shared by the workers.
pub struct DatabaseReader {
    server: Server,
    pool: Mutex<Vec<Client>>,
}

impl DatabaseReader {
    /// Connects once to check the connection.
    pub fn new(server: Server) -> anyhow::Result<Self> {
        let client = server.connect()?;
        Ok(Self {
            server,
            pool: Mutex::new(vec![client]),
        })
    }

    fn take(&self) -> anyhow::Result<Client> {
        let client = self.pool.lock().unwrap().pop();
        match client {
            Some(client) if !client.is_closed() => Ok(client),
            _ => self.server.connect(),
        }
    }

    fn give_back(&self, client: Client) {
        self.pool.lock().unwrap().push(client);
    }
}

/// The query for the rows of a catalogue in `table` in a cone, with the cone centre and
/// radius as parameters `$1` to `$3`. The columns are those of [`Rows::columns`], as
/// `float8`.
pub fn cone_query(catalogue: &Catalogue, table: &str) -> String {
    let params = &catalogue.params;
    let select: Vec<String> = Rows::columns(params)
        .iter()
        .map(|column| format!("({column})::float8"))
        .collect();
    format!(
        "SELECT {} FROM {} WHERE q3c_radial_query({}, {}, $1, $2, $3)",
        select.join(", "),
        table,
        params.ra_column,
        params.dec_column
    )
}

impl SourceReader for DatabaseReader {
    fn cone(&self, catalogue: &Catalogue, cone: Cone) -> anyhow::Result<Rows> {
        let Location::Database(table) = &catalogue.location else {
            bail!("{} is not read from the database", catalogue.name);
        };
        let query = cone_query(catalogue, table);
        let mut client = self.take()?;
        let rows = client
            .query(
                query.as_str(),
                &[&cone.ra, &cone.dec, &cone.radius],
            )
            .with_context(|| format!("failed to query {table}"))?;
        self.give_back(client);

        let n_columns = Rows::columns(&catalogue.params).len();
        let mut columns = vec![Vec::with_capacity(rows.len()); n_columns];
        for row in &rows {
            for (i, column) in columns.iter_mut().enumerate() {
                let value: Option<f64> = row.get(i);
                column.push(value.unwrap_or(f64::NAN));
            }
        }
        Ok(Rows::from_columns(&catalogue.params, columns))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn query() {
        let config = Config::parse(
            "source:\n  type: database\n  uri: x\ncatalogues:\n  tycho2:\n  twomass_xsc:\n",
        )
        .unwrap();
        let query = |i: usize| {
            let catalogue = &config.catalogues[i];
            let Location::Database(table) = &catalogue.location else {
                panic!("not a table");
            };
            cone_query(catalogue, table)
        };
        assert_eq!(
            query(0),
            "SELECT (ra)::float8, (decl)::float8, (r_ext)::float8 FROM catalogdb.twomass_xsc \
             WHERE q3c_radial_query(ra, decl, $1, $2, $3)"
        );
        assert_eq!(
            query(1),
            "SELECT (ramdeg)::float8, (demdeg)::float8, (pmra)::float8, (pmde)::float8, \
             (vtmag)::float8 FROM catalogdb.tycho2 \
             WHERE q3c_radial_query(ramdeg, demdeg, $1, $2, $3)"
        );
    }

    /// Reads a cone from the database in `SDSS_SKIES_TEST_DATABASE`.
    #[test]
    #[ignore = "needs a database with the SDSS catalogues"]
    fn database_cone() {
        let uri = std::env::var("SDSS_SKIES_TEST_DATABASE")
            .unwrap_or_else(|_| "postgresql://sdss_user@localhost:7502/sdss5db".to_owned());
        let config = Config::parse(&format!(
            "source:\n  type: database\n  uri: {uri}\ncatalogues:\n  tycho2:\n"
        ))
        .unwrap();
        let server = Server::new("test", &uri, std::time::Duration::from_secs(10)).unwrap();
        let reader = DatabaseReader::new(server).unwrap();
        let cone = Cone {
            ra: 193.359,
            dec: 37.169,
            radius: 0.75,
        };
        let rows = reader.cone(&config.catalogues[0], cone).unwrap();
        assert!(rows.len() > 10, "{} rows", rows.len());
        assert!(rows.mag.is_some() && rows.pmra.is_some());
    }
}
