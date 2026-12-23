# sdss-tron-rmq-bridge

Bridge between the [Tron](https://github.com/sdss/tron) hub and a RabbitMQ exchange with [CLU](https://clu.readthedocs.io) actors, so that actors can be migrated from one to the other in any order.

It is in development. For now it can only receive the output of Tron and show the messages that it would publish to RabbitMQ.

## Usage

```console
sdss-tron-rmq-bridge listen --tron-host localhost --actors tcc,mcp
```

connects to Tron and writes one JSON object to the standard output for each reply, with the routing key, headers and body of the message. It does not connect to RabbitMQ or send anything to Tron. If the connection is lost, it connects again.

| Option | Description |
| --- | --- |
| `--tron-host <HOST>` | Host where Tron is running. Defaults to `$SDSS_TRON_RMQ_BRIDGE_TRON_HOST` or `localhost`. |
| `--tron-port <PORT>` | Port for clients that do not log in. Defaults to `$SDSS_TRON_RMQ_BRIDGE_TRON_PORT` or 6093. |
| `-a`, `--actors <ACTOR>` | Show only the replies from these actors, separated by commas. |
| `--debug` | Log debug messages. |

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
- Replies that are not to a command sent through Tron have the routing key `reply.broadcast` and no `commander_id`.
- The replies to `keys getFor=<actor>` have the actor as the `sender` (Tron uses `keys_<actor>`), and `tron_cached` is true.
- Text that cannot be parsed is assigned to the keyword `UNPARSEDTEXT`, as Tron does.
