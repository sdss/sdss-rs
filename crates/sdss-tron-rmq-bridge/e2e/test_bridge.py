from __future__ import annotations

import asyncio
import inspect
import signal

import pytest
from clu import AMQPClient

from system import until


def bodies(client, sender: str) -> list[dict]:
    return [reply.body for reply in client.received if reply.sender == sender]


def is_connected(client) -> bool | None:
    """Whether the bridge is connected to Tron, according to its last status."""

    statuses = bodies(client, "tron")
    return statuses[-1]["connected"] if statuses else None


async def send(client, actor: str, command: str, timeout: float = 10):
    return await asyncio.wait_for(client.send_command(actor, command), timeout)


async def test_rabbitmq_to_legacy(system, start_client):
    client = await start_client()
    command = await send(client, "fliswarm", "status")
    assert command.status.did_succeed
    assert command.replies[0].message == {"status": ["NODE1", True, 1.5, "up"]}

    command = await send(client, "fliswarm", "broken")
    assert command.status.did_fail
    assert command.replies[-1].message == {"error": "it is broken; sorry"}

    commands = await asyncio.gather(
        *[send(client, "fliswarm", "status") for _ in range(20)]
    )
    assert all(command.status.did_succeed for command in commands)

    # An actor that is not in the configuration file.
    assert (await send(client, "nobody", "status")).status.did_fail


async def test_tron_to_migrated(system, tron):
    code, lines = await tron.command("hal", "version")
    assert code == ":"
    assert "version=1.2.3" in lines[-1]

    code, lines = await tron.command("hal", "broken")
    assert code == "f"
    assert r'error="it is \"broken\"; sorry"' in lines[-1]

    results = await asyncio.gather(*[tron.command("hal", "ping") for _ in range(20)])
    assert all(code == ":" for code, _ in results)


async def test_broadcasts_do_not_loop(system, tron, start_client):
    client = await start_client()
    assert (await send(client, "hal", "broadcast")).status.did_succeed
    system.legacy.write('0 0 w status="NODE1",F,2.5,"down"')
    await asyncio.sleep(1)
    assert [line for line in tron.lines if "temps=" in line] == [
        ".hal 0 hal w temps=1.5,nan; on=T"
    ]
    assert len([body for body in bodies(client, "hal") if "temps" in body]) == 1
    assert bodies(client, "fliswarm") == [{"status": ["NODE1", False, 2.5, "down"]}]


@pytest.mark.parametrize(
    "actor, command",
    [
        # hal and jaeger are migrated, and fliswarm legacy.
        pytest.param("hal", "relay", id="hal-jaeger-fliswarm"),
        pytest.param("fliswarm", "chain", id="fliswarm-hal-jaeger-fliswarm"),
    ],
)
async def test_chains(system, tron, start_client, actor, command):
    client = await start_client()
    for origin in ("Tron", "RabbitMQ"):
        system.legacy.commands.clear()
        if origin == "Tron":
            code, _ = await tron.command(actor, command)
            assert code == ":", origin
        else:
            assert (await send(client, actor, command)).status.did_succeed, origin
        assert system.legacy.commands[-1].endswith(" status"), origin


async def test_models(system, start_client):
    client = await start_client(models=["tron", "fliswarm"])
    fliswarm, tron = client.models["fliswarm"], client.models["tron"]
    await until(lambda: fliswarm["status"].value, 5, "values of fliswarm")
    assert fliswarm["version"].value == "9.9"
    # It is not the current state of the actor.
    assert fliswarm["text"].value is None
    await until(lambda: tron["connected"].value, 5, "values of tron")
    assert tron["unavailable"].value == []


async def test_load_model_values(system, start_client):
    if "load_model_values" not in inspect.signature(AMQPClient).parameters:
        pytest.skip("this version of CLU does not have load_model_values")
    client = await start_client(models=["fliswarm"], load_model_values=True)
    assert client.models["fliswarm"]["version"].value == "9.9"


async def test_legacy_actor_disconnects(system, start_client):
    client = await start_client()
    hang = asyncio.create_task(send(client, "fliswarm", "hang"))
    await until(lambda: system.legacy.commands[-1].endswith("hang"), 5, "command")
    system.legacy.disconnect()
    assert (await hang).status.did_fail

    def is_unavailable():
        return any("fliswarm" in body["unavailable"] for body in bodies(client, "tron"))

    await until(is_unavailable, 5, "status")
    assert (await send(client, "hub", "startNubs fliswarm")).status.did_succeed


async def test_migrated_actor_disconnects(system, tron):
    hang = asyncio.create_task(tron.command("hal", "hang"))
    await asyncio.sleep(0.5)
    assert not hang.done()
    system.kill("hal")
    code, lines = await hang
    assert code == "f"
    assert "disconnected from RabbitMQ" in lines[-1]

    code, lines = await tron.command("hal", "ping", timeout=1)
    assert code == "f"
    assert "not connected to RabbitMQ" in lines[-1]


async def test_tron_restarts(system, start_client):
    client = await start_client()
    hang = asyncio.create_task(send(client, "fliswarm", "hang"))
    await until(lambda: system.legacy.commands[-1].endswith("hang"), 5, "command")
    system.kill("tron")
    assert (await hang).status.did_fail
    await until(lambda: is_connected(client) is False, 2, "status")
    assert (await send(client, "fliswarm", "status")).status.did_fail

    system.start_process("tron")
    await until(lambda: is_connected(client), 20, "connection to Tron")


async def test_rabbitmq_restarts(system, tron, start_client):
    hang = asyncio.create_task(tron.command("hal", "hang", timeout=20))
    await asyncio.sleep(0.5)

    def change():
        system.legacy.node = "NODE2"
        system.legacy.write(f"0 0 i {system.legacy.status()}")

    try:
        await system.restart_rabbitmq(change)
        code, _ = await hang
        assert code == "f"
        # The change is published after connecting again, although the client does not ask.
        client = await start_client()

        def is_updated():
            values = [body.get("status") for body in bodies(client, "fliswarm")]
            return ["NODE2", True, 1.5, "up"] in values

        await until(is_updated, 25, "values of fliswarm")
    finally:
        system.legacy.node = "NODE1"
    # They are not guaranteed to connect again by themselves.
    system.kill("hal")
    system.kill("jaeger")


async def test_bridge_restarts(system, tron, start_client):
    client = await start_client()
    from_tron = asyncio.create_task(tron.command("hal", "hang"))
    to_tron = asyncio.create_task(send(client, "fliswarm", "hang"))
    await asyncio.sleep(0.5)
    bridge = system.processes["bridge"]
    bridge.send_signal(signal.SIGTERM)
    assert (await from_tron)[0] == "f"
    assert (await to_tron).status.did_fail
    assert await asyncio.to_thread(bridge.wait, 5) == 0
    await until(lambda: is_connected(client) is False, 2, "status")
