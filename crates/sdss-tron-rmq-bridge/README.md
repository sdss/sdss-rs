# sdss-tron-rmq-bridge

Bridge between the [Tron](https://github.com/sdss/tron) hub and a RabbitMQ exchange with [CLU](https://clu.readthedocs.io) actors, so that actors can be migrated from one to the other in any order.

It is in development. The actors connected to Tron (*legacy*) are available in RabbitMQ, and those connected to RabbitMQ (*migrated*) are available in Tron. An actor can command any other without knowing where it is connected.

If Tron is not needed at all, [`clu-middleware-tron`](https://github.com/sdss/clu-middleware-tron) connects one legacy actor directly to RabbitMQ. Do not use both for the same actor, since its replies would be duplicated.

## Usage

Create a YAML file with the actors that can be commanded from RabbitMQ, and the migrated actors with the port in which Tron connects to each one:

```yaml
legacy: [tcc, mcp, boss, keys]
migrated:
  cherno: { port: 19992 }
```

and run the bridge with

```console
sdss-tron-rmq-bridge run --config bridge.yaml --tron-host localhost
```

CLU clients and actors can then command the legacy actors as any other one, for example with `client.send_command("tcc", "axis status")`. The replies of all the actors are published, even if they are not in the file. Include `keys` to get the last values of the keywords of an actor with `keys getFor=<actor> <keyword> ...`, and `hub` for the commands of Tron itself. See [Migrating an actor](#migrating-an-actor) for the migrated actors.

| Option | Description |
| --- | --- |
| `-c`, `--config <FILE>` | YAML file with the actors. Defaults to `$SDSS_TRON_RMQ_BRIDGE_CONFIG`. |
| `--tron-host <HOST>` | Host where Tron is running. Defaults to `$SDSS_TRON_RMQ_BRIDGE_TRON_HOST` or `localhost`. |
| `--tron-port <PORT>` | Port for clients that do not log in. Defaults to `$SDSS_TRON_RMQ_BRIDGE_TRON_PORT` or 6093. |
| `--listen-host <HOST>` | Address in which to wait for Tron to connect to the migrated actors. Defaults to `$SDSS_TRON_RMQ_BRIDGE_LISTEN_HOST` or `127.0.0.1`. Use `0.0.0.0` if Tron is running in another host. |
| `--rabbitmq-url <URL>` | URL of RabbitMQ. Defaults to `$SDSS_TRON_RMQ_BRIDGE_RABBITMQ_URL` or `amqp://guest:guest@localhost:5672/%2f`. TLS (`amqps`) is not supported. |
| `--exchange <NAME>` | Exchange shared with the actors. Defaults to `$SDSS_TRON_RMQ_BRIDGE_EXCHANGE` or `sdss_exchange`, as in CLU. |
| `--debug` | Log debug messages, including the internal commands. |

**Warning:** Tron does not check who sends the commands to this port, so anyone who can publish to the exchange can command the actors in the file. In the same way, anyone who can connect to the ports of the migrated actors can command them. Restrict the access to RabbitMQ and to these ports.

### Commands to legacy actors

- Tron identifies a command with the name of the commander and a number. The bridge assigns a number to each command, and the replies have the original `command_id` and `commander_id`.
- In Tron, the commander is `RMQ` followed by the name of the client, with the characters that Tron does not accept replaced with underscores (`RMQ.my_client`). For commands sent by a migrated actor it is `<actor>.<actor>`, or the original commander and the actor (`APO.jose.cherno`) if it is running a command from Tron.
- Commands fail immediately if Tron is not connected. They are never sent later.
- The commands that are running fail if the connection to Tron is lost, the actor disconnects from Tron, or the bridge is stopped. They may still be running in the actor.
- The bridge uses the same queues as the actors (`<actor>_commands`), so it does not start if one of them is already connected to RabbitMQ.
- `get_schema`, which CLU uses to load the model of an actor, is answered by the bridge. See [Models](#models).

### Status

The bridge is also an actor in RabbitMQ, called `tron`, which reports if the connection to Tron works:

| Keyword | Description |
| --- | --- |
| `connected` | Whether the bridge is connected to Tron. |
| `actors` | List of actors connected to Tron. Not included if it is not known, such as when Tron is not connected. |
| `unavailable` | List of actors in the configuration file that are not connected to Tron. |

They are published when any of them changes and when the bridge connects to RabbitMQ, with the code `w` if Tron is not connected. The commands are `status`, `ping`, `version` and `get_schema`.

When `connected` is false, the last values of the keywords of the legacy actors may not be current. If the bridge stops normally it reports that it is not connected, but it cannot do it if it crashes. In that case the commands to `tron` fail immediately, so clients can use `tron ping` to check it.

### Reconnection

- If the connection to Tron or RabbitMQ is lost, the bridge connects again. It takes up to 20 seconds after Tron is available, and 5 for RabbitMQ.
- If the other host stops responding without closing the connection, it is considered lost in about 25 seconds. For RabbitMQ, the time can be changed by adding `?heartbeat=<seconds>` to the URL (10 by default; the connection is closed after two).
- The replies received while RabbitMQ is not available are not published. Ten seconds after connecting again to Tron or RabbitMQ, the bridge publishes the current values of the keywords of the actors that have a [schema](#models).
- Only one bridge can be connected to each virtual host of RabbitMQ.

### Migrating an actor

The bridge waits for Tron in one port for each migrated actor, and behaves as a legacy actor. To migrate an actor:

1. Stop the legacy actor.
2. In the configuration of Tron (`tron/config/<observatory>.json`), change the host and port of the actor to those of the bridge. The nub of the actor must be one of those for actors that use the `LegacyActor` class of CLU, such as `cherno`, `hal` or `jaeger`. Others, such as the one for the TCC, use a different protocol.
3. Move the actor from `legacy` to `migrated` in the file of the bridge, and start the bridge again. The commands that are running through it fail.
4. Start the actor in RabbitMQ.

Other actors and clients do not need changes. To go back, undo the steps and run `hub startNubs <actor>` in Tron.

- Tron does not connect to an actor by itself after it starts, so each time that the bridge connects to Tron it runs `hub startNubs` for the migrated actors that Tron has not connected to in three seconds. It logs a warning if Tron still does not connect to them.
- The commands from Tron have the `commander_id` `tron.<commander>.<actor>`.
- They fail immediately if the actor or the bridge are not connected to RabbitMQ. The ones running fail if the actor disconnects (it can take a few seconds), the connection to RabbitMQ is lost, or the bridge is stopped.
- Tron receives all the replies of the actor, except the internal ones that are not to its own commands. The replies to commands sent from RabbitMQ are not associated with a command in Tron.
- Keywords whose values are objects or nested lists cannot be represented in Tron and are not sent. The bridge logs a warning the first time.
- The replies that Tron repeats from a migrated actor are not published to RabbitMQ again.

### Models

CLU clients can load the models of the legacy actors if the bridge has their JSON schemas. Export the keywords defined in [`actorkeys`](https://github.com/sdss/actorkeys) with [`uv`](https://docs.astral.sh/uv/):

```console
uv run scripts/export_schemas.py schemas/
```

It writes one file for each actor (`tcc.json`), or only for those listed after the directory. Then add the directory to the configuration file. If it is relative, it is from the directory of that file.

```yaml
legacy: [tcc, mcp, boss, keys]
schemas: schemas/
```

- `get_schema` fails for the actors without a file. If a file is not valid, the bridge does not start. When `actorkeys` changes, export the schemas and start the bridge again.
- One second after sending a schema, the bridge requests the current values of the keywords from Tron and publishes them, so that the model of the client is not empty. It works with any version of CLU. They are internal replies with `tron_cached`, and all the clients receive them.
- Clients with a version of CLU that has the option `load_model_values` can also request the values themselves. In that case, include `keys` in `legacy`.
- The bridge infers the types of the values from the text, so a string without quotes can be, for example, a number. The schemas allow this.

### Show the output of Tron

```console
sdss-tron-rmq-bridge listen --tron-host localhost --actors tcc,mcp
```

writes the messages that would be published to the standard output, one JSON object per line. It does not connect to RabbitMQ or send anything to Tron. `--actors` (`-a`) is optional.

## Format of the messages

The line `OBSERVER.jose 12 tcc i AxePos=121.0,nan; inst="BOSS"` is converted to

```json
{
  "routing_key": "reply.OBSERVER.jose",
  "headers": {
    "message_code": "i",
    "commander_id": "OBSERVER.jose",
    "command_id": null,
    "sender": "tcc",
    "internal": false,
    "tron_commander_id": "OBSERVER.jose",
    "tron_command_id": 12,
    "tron_cached": false,
    "tron_raw": "OBSERVER.jose 12 tcc i AxePos=121.0,nan; inst=\"BOSS\""
  },
  "body": { "AxePos": [121.0, null], "inst": "BOSS" }
}
```

- Keywords with one value are converted to a scalar, with several to a list, and without values to null. This means that a list with a single element cannot be distinguished from a scalar.
- Values without quotes are converted to booleans (`T`, `F`), numbers or null (`None`, or empty) if possible. Values with quotes are always strings.
- NaN and infinite numbers are converted to null, since JSON does not have them.
- Message codes are converted to lowercase.
- `command_id` is null for commands that were not sent from RabbitMQ.
- Replies that are not to a command sent through Tron have the routing key `reply.broadcast` and no `commander_id`.
- The replies to `keys getFor=<actor>` have the actor as the `sender` (Tron uses `keys_<actor>`), and `tron_cached` is true.
- Text that cannot be parsed is assigned to the keyword `UNPARSEDTEXT`, as Tron does.

## Testing

The integration tests need a RabbitMQ server, and are skipped if its URL is not defined:

```console
docker run -d --rm --name rabbitmq -p 127.0.0.1:5672:5672 rabbitmq:4-alpine
SDSS_TRON_RMQ_BRIDGE_TEST_RABBITMQ_URL=amqp://guest:guest@127.0.0.1:5672/%2f cargo test -p sdss-tron-rmq-bridge
```

The end-to-end tests in [`e2e`](e2e) use the actual Tron, CLU actors and RabbitMQ. They include chains of commands between legacy and migrated actors, and restarts of each program. They need [`uv`](https://docs.astral.sh/uv/) and Docker, and use free ports of the local computer:

```console
cd e2e
uv run pytest
```

By default they use the versions in `uv.lock`; run `uv lock --upgrade` to update them. To test another version of CLU, for example the one in development:

```console
uv run --with "sdss-clu @ git+https://github.com/sdss/clu" pytest
```
