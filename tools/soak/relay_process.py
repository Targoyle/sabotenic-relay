import re
import subprocess
import time
from collections import Counter
from pathlib import Path

from ..nostr.nip11 import http_get

STARTED = re.compile(r"started listening address=(\S+)")
SERVING_METRICS = re.compile(r"serving metrics listen=(\S+)")
PROBLEM = re.compile(r"\bERROR\b|panicked")
WARNING = re.compile(r"\bWARN\s+\S+?:\s+(.*?)(?=\s+[a-z_]+=|$)")
METRIC = re.compile(r"^sabotenic_(\S+) (\S+)$", re.MULTILINE)
PROCESS_MEMORY = re.compile(r"^(VmRSS|VmHWM|RssAnon|RssFile):\s+(\d+) kB$", re.MULTILINE)
DATABASE_FIGURE = re.compile(r"^([a-z ]+): (\d+)$", re.MULTILINE)
POLL_SECONDS = 0.02
COMMAND_TIMEOUT_SECONDS = 60


class RelayFailed(Exception):
    pass


def parse_metrics(text: str) -> dict[str, float]:
    return {name: float(value) for name, value in METRIC.findall(text)}


def parse_process_memory(text: str) -> dict[str, int]:
    return {name: int(kib) * 1024 for name, kib in PROCESS_MEMORY.findall(text)}


def parse_database_figures(text: str) -> dict[str, int]:
    return {name: int(value) for name, value in DATABASE_FIGURE.findall(text)}


def problem_lines(log: str) -> list[str]:
    return [line for line in log.splitlines() if PROBLEM.search(line)]


def count_warnings(log: str) -> dict[str, int]:
    return dict(Counter(WARNING.findall(log)).most_common())


class RelayProcess:
    def __init__(self, binary: Path, config: Path, log: Path) -> None:
        self.binary = binary
        self.config = config
        self._log = log
        self._log_start = 0
        self._process: subprocess.Popen[bytes] | None = None
        self.address = ""
        self.metrics_address = ""

    @property
    def url(self) -> str:
        return f"ws://{self.address}"

    @property
    def process(self) -> subprocess.Popen[bytes]:
        if self._process is None:
            raise RelayFailed("the relay has not been started")
        return self._process

    def launch(self) -> None:
        self._log.touch()
        self._log_start = self._log.stat().st_size
        with self._log.open("ab") as log:
            self._process = subprocess.Popen(
                [self.binary, "--config", self.config],
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=log,
            )

    def start(self, timeout: float = 30.0) -> None:
        self.launch()
        self.address = self.wait_for_line(STARTED, timeout)
        self.metrics_address = self.wait_for_line(SERVING_METRICS, timeout)

    def log(self) -> str:
        with self._log.open("rb") as log:
            log.seek(self._log_start)
            return log.read().decode("utf-8", "replace")

    def wait_for_line(self, pattern: re.Pattern[str], timeout: float) -> str:
        deadline = time.monotonic() + timeout
        while True:
            exit_code = self.process.poll()
            found = pattern.search(self.log())
            if found:
                return found.group(found.lastindex or 0)
            if exit_code is not None:
                raise RelayFailed(f"the relay exited with {exit_code}:\n{self.log()[-2000:]}")
            if time.monotonic() > deadline:
                raise RelayFailed(f"no line matched {pattern.pattern!r} in {timeout} seconds")
            time.sleep(POLL_SECONDS)

    def _about_process(self, name: str) -> str:
        file = Path(f"/proc/{self.process.pid}/{name}")
        return file.read_text(encoding="utf-8", errors="replace")

    def memory(self) -> dict[str, int]:
        return parse_process_memory(self._about_process("status"))

    def memory_mappings(self) -> str:
        return self._about_process("smaps")

    def metrics(self) -> dict[str, float]:
        response = http_get(f"http://{self.metrics_address}/metrics", {})
        if response.status != 200:
            raise RelayFailed(f"the metrics endpoint returned HTTP status {response.status}")
        return parse_metrics(response.body.decode("utf-8"))

    def terminate(self, timeout: float) -> int | None:
        self.process.terminate()
        try:
            return self.process.wait(timeout)
        except subprocess.TimeoutExpired:
            return None

    def kill(self) -> None:
        if self._process is not None and self._process.poll() is None:
            self._process.kill()
            self._process.wait()

    def generate_key(self, path: Path) -> None:
        made = subprocess.run(
            [self.binary, "generate-key", path],
            capture_output=True,
            text=True,
            timeout=COMMAND_TIMEOUT_SECONDS,
            check=False,
        )
        if made.returncode != 0:
            raise RelayFailed(f"generate-key failed: {made.stderr.strip()}")

    def command(self, name: str, *options: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [self.binary, name, "--config", self.config, *options],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            encoding="utf-8",
            timeout=COMMAND_TIMEOUT_SECONDS,
            check=False,
        )

    def database_problem(self) -> str | None:
        result = self.command("check-database")
        if result.returncode == 0:
            return None
        return f"check-database exited with {result.returncode}: {result.stdout}{result.stderr}"

    def database_figures(self) -> dict[str, int]:
        result = self.command("database-stats")
        if result.returncode != 0:
            raise RelayFailed(f"database-stats exited with {result.returncode}: {result.stderr}")
        return parse_database_figures(result.stdout)
