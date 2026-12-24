# Changelog

## Next release

### 🚀 New

- [#8](https://github.com/sdss/sdss-rs/pull/8): Initial version. The `run` command publishes to RabbitMQ the replies of the actors connected to Tron, and sends to Tron the commands received from RabbitMQ. The `listen` command shows the messages that would be published.
- [#9](https://github.com/sdss/sdss-rs/pull/9): Add the `migrated` section to the configuration file and the `--listen-host` option, to make the actors connected to RabbitMQ available in Tron.
- [#10](https://github.com/sdss/sdss-rs/pull/10): Answer `get_schema` for the legacy actors with the JSON schemas in the directory `schemas` of the configuration file, and publish the current values of their keywords afterwards. Add the script `export_schemas.py` to create the schemas from `actorkeys`.
- [#11](https://github.com/sdss/sdss-rs/pull/11): Add the actor `tron`, which reports whether the bridge is connected to Tron and the actors that are available. Publish the current values of the keywords after connecting again to Tron or RabbitMQ, and detect faster the connections that are lost without being closed.

### ⚙️ Engineering

- [#12](https://github.com/sdss/sdss-rs/pull/12): Add end-to-end tests with Tron, CLU actors and RabbitMQ.
