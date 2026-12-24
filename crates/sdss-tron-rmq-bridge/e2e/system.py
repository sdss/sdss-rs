"""The programs used in the tests: RabbitMQ, Tron, the bridge and the actors."""

from __future__ import annotations

import asyncio
import json
import os
import pathlib
import re
import socket
import subprocess
import sys
import time
import uuid

HERE = pathlib.Path(__file__).parent
MIGRATED = {"hal": ("jaeger", "relay"), "jaeger": ("fliswarm", "status")}


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


async def until(condition, timeout: float, what: str):
    """Waits until the condition returns something true, and returns it."""

    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if result := condition():
            return result
        await asyncio.sleep(0.05)
    raise AssertionError(f"timed out: {what}")


class TronClient:
    """A client of Tron, such as STUI."""

    number = 0

    async def connect(self, port: int):
        self.lines: list[str] = []
        self.reader, self.writer = await asyncio.open_connection("127.0.0.1", port)
        self.task = asyncio.create_task(self.read())
        # Tron stops for one second after each connection.
        await asyncio.sleep(1.2)
        return self

    async def read(self):
        while line := await self.reader.readline():
            self.lines.append(line.decode().strip())

    def close(self):
        self.task.cancel()
        self.writer.close()

    async def command(self, actor: str, command: str, commander="APO.test", timeout=10):
        """Sends a command and returns its last code and the lines received."""

        TronClient.number += 1
        prefix = f"{commander} {TronClient.number} {actor} "
        self.writer.write(f"{prefix}{command}\n".encode())

        def done():
            lines = [line for line in self.lines if line.startswith(prefix)]
            if lines and (code := lines[-1][len(prefix)].lower()) in ":f":
                return code, lines

        return await until(done, timeout, f"{actor} {command}")


class LegacyActor:
    """An actor connected to Tron, that replies to any command."""

    def __init__(self, tron_port: int):
        self.port = free_port()
        self.tron_port = tron_port
        self.node = "NODE1"
        self.commands: list[str] = []
        self.writers: list[asyncio.StreamWriter] = []
        self.tasks: set[asyncio.Task] = set()

    async def start(self):
        self.server = await asyncio.start_server(self.serve, "127.0.0.1", self.port)

    def status(self) -> str:
        return f'status="{self.node}",T,1.5,"up"'

    def write(self, line: str):
        self.writers[-1].write(f"{line}\n".encode())

    async def serve(self, reader, writer):
        self.writers.append(writer)
        self.write("1 0 i yourUserID=1")
        self.write(f'0 0 i version="9.9"; {self.status()}; text="old"')
        while line := (await reader.readline()).decode().strip():
            self.commands.append(line)
            match = re.match(r"\S+ (\d+) ?(.*)", line)
            assert match
            number, command = match.groups()
            if command == "hang":
                self.write(f"1 {number} >")
            elif command == "broken":
                self.write(f'1 {number} f error="it is broken; sorry"')
            elif command == "chain":
                task = asyncio.create_task(self.chain(line.split()[0], number))
                self.tasks.add(task)
            else:
                self.write(f"1 {number} i {self.status()}")
                self.write(f"1 {number} :")

    async def chain(self, commander: str, number: str):
        """Commands a migrated actor as CLU does, through another connection to Tron."""

        client = await TronClient().connect(self.tron_port)
        code, _ = await client.command("hal", "relay", f"{commander}.fliswarm")
        self.write(f"1 {number} {code}")
        client.close()

    def disconnect(self):
        self.writers[-1].close()


class System:
    def __init__(self, directory: pathlib.Path, bridge: str):
        self.directory = directory
        self.bridge = bridge
        self.rabbitmq_port = free_port()
        self.tron_port = free_port()
        self.migrated_ports = {name: free_port() for name in MIGRATED}
        self.container = f"sdss-tron-rmq-bridge-e2e-{uuid.uuid4().hex[:8]}"
        self.legacy = LegacyActor(self.tron_port)
        self.processes: dict[str, subprocess.Popen] = {}

    async def start(self):
        self.write_configuration()
        await self.legacy.start()
        port = f"127.0.0.1:{self.rabbitmq_port}:5672"
        command = ["docker", "run", "-d", "--name", self.container, "-p", port]
        subprocess.run([*command, "rabbitmq:4-alpine"], check=True, capture_output=True)
        self.start_process("tron")
        await self.rabbitmq_ready()
        for name in [*MIGRATED, "bridge"]:
            self.start_process(name)

    def stop(self):
        for process in self.processes.values():
            process.kill()
            process.wait()
        subprocess.run(
            ["docker", "rm", "-f", self.container], check=False, capture_output=True
        )

    def write_configuration(self):
        import tron

        config = self.directory / "tron"
        config.mkdir()
        hub = pathlib.Path(tron.__file__).parent / "config" / "hub.json"
        (config / "hub.json").write_text(hub.read_text())
        ports = {"fliswarm": self.legacy.port, **self.migrated_ports}
        actors = {
            name: {"host": "127.0.0.1", "port": port, "actorName": name}
            for name, port in ports.items()
        }
        local = {"nubs": ["client", *actors], "actors": actors}
        local.update({"httpHost": "localhost", "httpRoot": "/"})
        (config / "local.json").write_text(json.dumps(local))

        script = HERE.parent / "scripts" / "export_schemas.py"
        schemas = self.directory / "schemas"
        subprocess.run([sys.executable, script, schemas, "fliswarm"], check=True)

        # JSON is valid YAML.
        migrated = {name: {"port": port} for name, port in self.migrated_ports.items()}
        bridge = {
            "legacy": ["fliswarm", "keys", "hub"],
            "migrated": migrated,
            "schemas": "schemas",
        }
        (self.directory / "bridge.yaml").write_text(json.dumps(bridge))

    def start_process(self, name: str):
        if name == "tron":
            command = [sys.executable, HERE / "run_tron.py", self.tron_port]
        elif name == "bridge":
            url = f"amqp://guest:guest@127.0.0.1:{self.rabbitmq_port}/%2f"
            command = [self.bridge, "--debug", "run", "--config"]
            command += [self.directory / "bridge.yaml", "--tron-host", "127.0.0.1"]
            command += ["--tron-port", self.tron_port, "--rabbitmq-url", url]
        else:
            command = [sys.executable, HERE / "run_actor.py", name, self.rabbitmq_port]
            command += MIGRATED[name]
        environment = {
            **os.environ,
            "CONFIG_DIR": str(self.directory / "tron"),
            "OBSERVATORY": "LOCAL",
            "TRON_LOG_DIR": str(self.directory / "logs"),
        }
        with open(self.directory / f"{name}.log", "a") as log:
            self.processes[name] = subprocess.Popen(
                [str(argument) for argument in command],
                stdout=log,
                stderr=log,
                env=environment,
                cwd=self.directory,
            )

    def kill(self, name: str):
        self.processes[name].kill()
        self.processes[name].wait()

    async def rabbitmq_ready(self):
        """Waits until RabbitMQ replies, not only until the port is open."""

        for _ in range(300):
            try:
                reader, writer = await asyncio.open_connection(
                    "127.0.0.1", self.rabbitmq_port
                )
                writer.write(b"AMQP\0\0\x09\x01")
                reply = await asyncio.wait_for(reader.read(1), 5)
                writer.close()
                if reply:
                    return
            except OSError:
                pass
            await asyncio.sleep(0.1)
        raise AssertionError("RabbitMQ did not start")

    async def restart_rabbitmq(self, meanwhile=lambda: None):
        async def docker(*arguments):
            process = await asyncio.create_subprocess_exec(
                "docker", *arguments, self.container, stdout=subprocess.DEVNULL
            )
            assert await process.wait() == 0

        await docker("stop", "-t", "1")
        meanwhile()
        await docker("start")
        await self.rabbitmq_ready()

    async def ready(self):
        """Waits until everything is connected, starting what is not running."""

        for name, process in self.processes.items():
            if process.poll() is not None:
                self.start_process(name)

        async def is_ready() -> bool:
            tron = TronClient()
            try:
                await tron.connect(self.tron_port)
                for name in ["fliswarm", *MIGRATED]:
                    code, _ = await tron.command(name, "ping", timeout=2)
                    if code != ":":
                        return False
                code, _ = await tron.command("jaeger", "relay", timeout=2)
                return code == ":"
            except (AssertionError, OSError):
                return False
            finally:
                if hasattr(tron, "writer"):
                    tron.close()

        end = time.monotonic() + 40
        while time.monotonic() < end:
            if await is_ready():
                return
            for name, process in self.processes.items():
                if process.poll() is not None:
                    raise AssertionError(f"{name} stopped: {self.log(name)}")
            await asyncio.sleep(0.5)
        logs = "\n".join(self.log(name) for name in self.processes)
        raise AssertionError(f"the system did not become ready: {logs}")

    def log(self, name: str) -> str:
        """Returns the end of the log of a program."""

        lines = (self.directory / f"{name}.log").read_text().splitlines()
        return "\n".join([f"--- {name}", *lines[-15:]])
