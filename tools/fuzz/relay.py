import asyncio
import json
import re
import struct
import zlib
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from ..nostr.event import to_json
from .corpus import ADMIN, RELAY_URL
from .wire import HOST, Target, dial

START_PATIENCE = 60.0
STOP_PATIENCE = 30.0

NO_RATES = """
max_connections_per_ip = 0
event_rate_per_sec = 0
event_burst = 0
req_rate_per_sec = 0
req_burst = 0
write_cost_per_sec_per_ip = 0
write_cost_burst_per_ip = 0
max_stored_mib_per_day_per_ip = 0
"""

ALL_NIPS = """
[nips]
nip04 = true
nip37 = true
nip42 = true
nip50 = true
nip59 = true
nip62 = true
nip77 = true
nip78 = true
nip86 = true
"""

EVERYTHING_SERVER = """
public_url = "{url}"
secret_key_file = "{folder}/relay.key"
"""

EVERYTHING = """
[management]
admins = ["{admin}"]
state_file = "{folder}/management.json"
[web]
search_page = true
icon = "{folder}/icon.png"
[access_log]
enabled = true
queries = true
dir = "{folder}/access"
[sync]
idle_timeout_secs = 2
"""

TIGHT_LIMITS = """
created_at_future_secs = 0
handshake_timeout_secs = 1
ping_interval_secs = 1
idle_timeout_secs = 4
message_timeout_secs = 2
max_filter_values_per_ip = 25000
max_subscription_memory_mib = 1
max_subscription_memory_percent_per_ip = 0
send_buffer_bytes = 524288
send_buffer_grace_secs = 1
max_send_memory_mib = 3
"""

TIGHT_STORAGE = """
map_size_mib = 16
write_budget = 128
query_budget = 64
query_slice_bytes = 4096
max_query_effort = 20000
write_queue_bytes = 262144
query_threads = 1
expiration_sweep_secs = 1
max_deletion_marks = 50
max_vanish_marks = 5
max_vanished_wraps = 5
"""


@dataclass(frozen=True)
class Profile:
    server: str = ""
    storage: str = "map_size_mib = 1024"
    limits: str = ""
    rest: str = ""


PROFILES = {
    "default": Profile(),
    "everything": Profile(
        EVERYTHING_SERVER, "map_size_mib = 1024", NO_RATES, ALL_NIPS + EVERYTHING
    ),
    "tight": Profile(
        EVERYTHING_SERVER + "workers = 2\n",
        TIGHT_STORAGE,
        NO_RATES + TIGHT_LIMITS,
        ALL_NIPS
        + EVERYTHING
        + "max_records = 1000\nmax_memory_mib = 1\nmax_memory_per_ip_mib = 0\n",
    ),
}


def _png() -> bytes:
    def chunk(name: bytes, data: bytes) -> bytes:
        checksum = zlib.crc32(name + data)
        return struct.pack(">I", len(data)) + name + data + struct.pack(">I", checksum)

    header = struct.pack(">IIBBBBB", 1, 1, 8, 0, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(b"\x00\x00"))
        + chunk(b"IEND", b"")
    )


class RelayFailed(Exception):
    pass


class RelayProcess:
    def __init__(self, binary: Path, folder: Path, profile: str) -> None:
        self.binary = binary
        self.folder = folder
        self.log = folder / "relay.log"
        self.config = folder / "relay.toml"
        self.crowd = folder / "crowd.jsonl"
        self._process: asyncio.subprocess.Process | None = None
        self.profile = PROFILES[profile]

    async def prepare(self, crowd: list[dict[str, Any]]) -> None:
        self.folder.mkdir(parents=True)
        folder = self.folder.as_posix()
        fields = {"url": RELAY_URL, "folder": folder, "admin": ADMIN.pubkey}
        profile = self.profile
        self.config.write_text(
            f'[server]\nlisten = "{HOST}:0"\n{profile.server.format(**fields)}\n'
            f'[storage]\npath = "{folder}/db"\n{profile.storage}\n'
            f"[limits]\n{profile.limits}\n"
            f'[metrics]\nlisten = "{HOST}:0"\nlog_interval_secs = 0\n'
            f"{profile.rest.format(**fields)}",
            encoding="utf-8",
        )
        (self.folder / "icon.png").write_bytes(_png())
        self.crowd.write_text("".join(to_json(event) + "\n" for event in crowd), encoding="utf-8")
        if "secret_key_file" in profile.server:
            await self.command("generate-key", f"{folder}/relay.key")
        await self.command("import", "--config", str(self.config), "--input", str(self.crowd))

    async def command(self, *arguments: str) -> str:
        process = await asyncio.create_subprocess_exec(
            str(self.binary),
            *arguments,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.STDOUT,
        )
        output, _ = await process.communicate()
        text = output.decode("utf-8", "replace")
        if process.returncode != 0:
            raise RelayFailed(f"{arguments[0]} が終了コード {process.returncode} で失敗: {text}")
        return text

    async def start(self) -> Target:
        with self.log.open("ab") as log:
            self._process = await asyncio.create_subprocess_exec(
                str(self.binary), "--config", str(self.config), stdout=log, stderr=log
            )
        async with asyncio.timeout(START_PATIENCE):
            while True:
                text = self.log.read_text(encoding="utf-8", errors="replace")
                main = re.findall(rf"started listening.*address={HOST}:(\d+)", text)
                metrics = re.findall(rf"serving metrics.*listen={HOST}:(\d+)", text)
                if main and metrics:
                    return Target(int(main[-1]), int(metrics[-1]))
                if self._process.returncode is not None:
                    raise RelayFailed(f"リレーが起動しない: {text}")
                await asyncio.sleep(0.05)

    @property
    def is_running(self) -> bool:
        return self._process is not None and self._process.returncode is None

    def anonymous_kib(self) -> int | None:
        if self._process is None:
            return None
        try:
            status = Path(f"/proc/{self._process.pid}/status").read_text(encoding="ascii")
        except OSError:
            return None
        found = re.search(r"RssAnon:\s+(\d+) kB", status)
        return int(found[1]) if found else None

    async def stop(self) -> int:
        process = self._process
        if process is None:
            raise RelayFailed("リレーは起動していない")
        if process.returncode is None:
            process.terminate()
        try:
            async with asyncio.timeout(STOP_PATIENCE):
                return await process.wait()
        except TimeoutError:
            process.kill()
            await process.wait()
            raise RelayFailed("停止の要求から時間内に終了しない") from None

    def complaints(self) -> list[str]:
        found = {}
        for line in self.log.read_text(encoding="utf-8", errors="replace").splitlines():
            if re.search(r" (WARN|ERROR) |panicked|overflow", line):
                key = re.sub(r"\d+", "#", line.split(" ", 1)[-1])[:160]
                found.setdefault(key, line)
        return list(found.values())


async def read_gauges(target: Target, source: str) -> dict[str, float]:
    reader, writer = await dial(target.metrics_port, source)
    try:
        writer.write(b"GET /metrics HTTP/1.1\r\nHost: relay.example\r\n\r\n")
        async with asyncio.timeout(target.patience * 2):
            response = await reader.read(-1)
    finally:
        writer.close()
    _, _, body = response.decode("ascii").partition("\r\n\r\n")
    gauges = {}
    for line in body.splitlines():
        if line.startswith("sabotenic_"):
            name, _, value = line.rpartition(" ")
            gauges[name.removeprefix("sabotenic_")] = float(value)
    return gauges


def dump_summary(summary: dict[str, Any]) -> str:
    return json.dumps(summary, ensure_ascii=False, indent=2)
