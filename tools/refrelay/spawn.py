import contextlib
import subprocess
import sys
from collections.abc import Iterator
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


@contextlib.contextmanager
def spawn_refrelay(*options: str) -> Iterator[str]:
    process = subprocess.Popen(
        [sys.executable, "-m", "tools.refrelay", "--port", "0", *options],
        cwd=ROOT,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        text=True,
    )
    try:
        line = process.stdout.readline().strip()
        if not line.isdigit():
            raise RuntimeError(f"参照実装リレーの起動に失敗した（出力: {line!r}）")
        yield f"ws://127.0.0.1:{line}"
    finally:
        process.terminate()
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        process.stdout.close()
