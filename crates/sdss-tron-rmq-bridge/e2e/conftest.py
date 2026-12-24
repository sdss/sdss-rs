from __future__ import annotations

import json
import os
import subprocess
import warnings

import pytest
from clu import AMQPClient

from system import HERE, System, TronClient


def build_bridge() -> str:
    """Returns the path to the bridge, after compiling it if necessary."""

    if path := os.environ.get("SDSS_TRON_RMQ_BRIDGE_BIN"):
        return os.path.abspath(path)
    result = subprocess.run(
        ["cargo", "build", "--message-format=json"],
        cwd=HERE.parent,
        check=True,
        stdout=subprocess.PIPE,
    )
    messages = [json.loads(line) for line in result.stdout.splitlines()]
    return next(m["executable"] for m in messages if m.get("executable"))


@pytest.fixture(scope="session")
async def running_system(tmp_path_factory):
    system = System(tmp_path_factory.mktemp("system"), build_bridge())
    try:
        await system.start()
        yield system
    finally:
        system.stop()


@pytest.fixture
async def system(running_system):
    """The system with everything connected, also after a test that stops something."""

    await running_system.ready()
    return running_system


@pytest.fixture
async def tron(system):
    """A client of Tron."""

    client = await TronClient().connect(system.tron_port)
    yield client
    client.close()


@pytest.fixture
async def start_client(system):
    """Starts CLU clients that store the replies in ``received``."""

    clients = []

    async def start(**kwargs):
        name = f"client-{os.urandom(3).hex()}"
        client = AMQPClient(name, port=system.rabbitmq_port, **kwargs)
        client.received = []
        client.add_reply_callback(client.received.append)
        await client.start()
        clients.append(client)
        return client

    yield start
    for client in clients:
        with warnings.catch_warnings():
            warnings.simplefilter("ignore")
            await client.stop()
