import json
import time
from collections import deque
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass
from typing import Any

MAX_EXCHANGES = 5000
MAX_CHARACTERS_PER_LINE = 300
ID_CHARACTERS = 12

Data = str | bytes
Record = Callable[[str, Data], None]


@dataclass(frozen=True)
class Exchange:
    seconds: float
    connection: int
    direction: str
    data: Data


class Exchanges:
    def __init__(self) -> None:
        self._started_at = time.monotonic()
        self._connections = 0
        self._total = 0
        self._latest: deque[Exchange] = deque(maxlen=MAX_EXCHANGES)

    def record_of_new_connection(self) -> Record:
        self._connections += 1
        connection = self._connections

        def record(direction: str, data: Data) -> None:
            self._total += 1
            seconds = time.monotonic() - self._started_at
            self._latest.append(Exchange(seconds, connection, direction, data))

        return record

    def describe(self) -> str:
        omitted = self._total - len(self._latest)
        lines = [f"（古い {omitted} 件は省略）"] if omitted else []
        lines += (
            f"{exchange.seconds:7.3f} 秒 接続 {exchange.connection} "
            f"{exchange.direction} {_describe_data(exchange.data)}"
            for exchange in self._latest
        )
        return "\n".join(lines)


_current: ContextVar[Exchanges | None] = ContextVar("exchanges", default=None)


@contextmanager
def recorded_exchanges() -> Iterator[Exchanges]:
    exchanges = Exchanges()
    token = _current.set(exchanges)
    try:
        yield exchanges
    finally:
        _current.reset(token)


def record_of_new_connection() -> Record:
    exchanges = _current.get()
    if exchanges is None:
        return lambda _direction, _data: None
    return exchanges.record_of_new_connection()


def _describe_data(data: Data) -> str:
    try:
        text = json.dumps(_abbreviate(json.loads(data)), separators=(",", ":"))
    except (ValueError, RecursionError):
        text = repr(data[:MAX_CHARACTERS_PER_LINE])
    if len(text) <= MAX_CHARACTERS_PER_LINE:
        return text
    return f"{text[:MAX_CHARACTERS_PER_LINE]}…（{len(data)} 文字）"


def _abbreviate(message: Any) -> Any:
    if not isinstance(message, list):
        return message
    return [_abbreviate_event(item) if _is_event(item) else item for item in message]


def _is_event(item: Any) -> bool:
    return isinstance(item, dict) and isinstance(item.get("id"), str) and "sig" in item


def _abbreviate_event(event: dict[str, Any]) -> dict[str, Any]:
    return {
        "id": event["id"][:ID_CHARACTERS],
        "kind": event.get("kind"),
        "created_at": event.get("created_at"),
    }
