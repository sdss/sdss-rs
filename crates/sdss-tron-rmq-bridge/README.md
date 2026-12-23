# sdss-tron-rmq-bridge

Bridge between the [Tron](https://github.com/sdss/tron) hub and a RabbitMQ exchange with [CLU](https://clu.readthedocs.io) actors, so that actors can be migrated from one to the other in any order.

It is in development. It publishes to RabbitMQ the replies of the actors connected to Tron, and sends to Tron the commands for them. Actors that are only in RabbitMQ are not available in Tron yet.

If Tron is not needed at all, [`clu-middleware-tron`](https://github.com/sdss/clu-middleware-tron) connects one legacy actor directly to RabbitMQ. Do not use both for the same actor, since its replies would be duplicated.

## Usage

Create a YAML file with the actors that can be commanded from RabbitMQ:

```yaml
legacy: [tcc, mcp, boss, keys]
```

and run the bridge with

```console
sdss-tron-rmq-bridge run --config bridge.yaml --tron-host localhost
```

CLU clients and actors can then command the legacy actors as any other one, for example with `client.send_command("tcc", "axis status")`. The replies of all the actors are published, even if they are not in the file. Include `keys` to get the last values of the keywords of an actor with `keys getFor=<actor> <keyword> ...`, and `hub` for the commands of Tron itself.

| Option | Description |
| --- | --- |
| `-c`, `--config <FILE>` | YAML file with the actors. Defaults to `$SDSS_TRON_RMQ_BRIDGE_CONFIG`. |
| `--tron-host <HOST>` | Host where Tron is running. Defaults to `$SDSS_TRON_RMQ_BRIDGE_TRON_HOST` or `localhost`. |
| `--tron-port <PORT>` | Port for clients that do not log in. Defaults to `$SDSS_TRON_RMQ_BRIDGE_TRON_PORT` or 6093. |
| `--rabbitmq-url <URL>` | URL of RabbitMQ. Defaults to `$SDSS_TRON_RMQ_BRIDGE_RABBITMQ_URL` or `amqp://guest:guest@localhost:5672/%2f`. TLS (`amqps`) is not supported. |
| `--exchange <NAME>` | Exchange shared with the actors. Defaults to `$SDSS_TRON_RMQ_BRIDGE_EXCHANGE` or `sdss_exchange`, as in CLU. |
| `--debug` | Log debug messages, including the internal commands. |

**Warning:** Tron does not check who sends the commands to this port, so anyone who can publish to the exchange can command the actors in the file. Restrict the access to RabbitMQ.

### Commands

- Tron identifies a command with the name of the commander and a number. The bridge assigns a number to each command, and the replies have the original `command_id` and `commander_id`.
- In Tron, the commander is `RMQ` followed by the name of the client, with the characters that Tron does not accept replaced with underscores (`RMQ.my_client`).
- Commands fail immediately if Tron is not connected. They are never sent later.
- The commands that are running fail if the connection to Tron is lost, the actor disconnects from Tron, or the bridge is stopped. They may still be running in the actor.
- The bridge uses the same queues as the actors (`<actor>_commands`), so it does not start if one of them is already connected to RabbitMQ.
- `get_schema`, which CLU uses to load the model of an actor, always fails.

If the connection to Tron or RabbitMQ is lost, the bridge connects again. The replies received while RabbitMQ is not available are not published.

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
