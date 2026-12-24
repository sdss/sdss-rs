"""Runs a migrated actor. The arguments are the name, the port of RabbitMQ, and the actor
and command to which to send ``relay``."""

import asyncio
import sys

from clu import AMQPActor
from clu.parsers.click import command_parser

name, port, relay_actor, relay_command = sys.argv[1:]


@command_parser.command()
async def relay(command):
    """Runs a command in another actor."""

    child = await command.send_command(relay_actor, relay_command)
    if child.status.did_fail:
        return command.fail(error=f"{relay_actor} failed")
    return command.finish(relayed=True)


@command_parser.command()
async def hang(command):
    """Does not finish."""

    await asyncio.sleep(3600)


@command_parser.command()
async def broken(command):
    return command.fail(error='it is "broken"; sorry')


@command_parser.command()
async def broadcast(command):
    command.actor.write("w", {"temps": [1.5, float("nan")], "on": True}, broadcast=True)
    return command.finish()


async def main():
    actor = AMQPActor(name, port=int(port), version="1.2.3", additional_properties=True)
    await actor.start()
    await actor.run_forever()


asyncio.run(main())
