import json
from dataclasses import asdict, dataclass, fields
from pathlib import Path
from typing import Any

from .errors import SetupError
from .events import CREATED_AT_ORDERS, Spec

FORMAT = 1


@dataclass(frozen=True)
class Dataset:
    run_id: str
    authors: int
    tags: int
    kinds: tuple[int, ...]
    content_bytes: int
    created_at: int
    created_at_spread: int
    events: int
    created_at_order: str = "random"

    def spec(self) -> Spec:
        return Spec(
            run_id=self.run_id,
            authors=self.authors,
            tags=self.tags,
            kinds=self.kinds,
            content_bytes=self.content_bytes,
            created_at=self.created_at,
            created_at_spread=self.created_at_spread,
            created_at_order=self.created_at_order,
            events=self.events,
        )

    def save(self, path: Path) -> None:
        text = json.dumps({"format": FORMAT, **asdict(self)}, indent=2)
        try:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text + "\n", encoding="utf-8", newline="\n")
        except OSError as error:
            raise SetupError(f"データセット定義の書き込みに失敗した: {error}") from error

    @classmethod
    def load(cls, path: Path) -> "Dataset":
        try:
            raw = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError) as error:
            raise SetupError(f"データセット定義の読み込みに失敗した: {error}") from error
        if not isinstance(raw, dict) or raw.get("format") != FORMAT:
            raise SetupError(f"データセット定義の形式が不正: {path}")
        raw = {"created_at_order": "random", **raw}
        try:
            values = {field.name: raw[field.name] for field in fields(cls)}
            values["kinds"] = tuple(values["kinds"])
        except (KeyError, TypeError) as error:
            raise SetupError(
                f"データセット定義の必須項目が欠落しているか型が不正: {path}"
            ) from error
        if not _is_valid(values):
            raise SetupError(f"データセット定義の値が有効範囲外: {path}")
        return cls(**values)


def _is_int(value: Any, minimum: int) -> bool:
    return isinstance(value, int) and not isinstance(value, bool) and value >= minimum


def _is_valid(values: dict[str, Any]) -> bool:
    positive = ("authors", "tags", "content_bytes", "events")
    not_negative = ("created_at", "created_at_spread")
    return (
        isinstance(values["run_id"], str)
        and all(_is_int(values[name], 1) for name in positive)
        and all(_is_int(values[name], 0) for name in not_negative)
        and values["created_at_order"] in CREATED_AT_ORDERS
        and bool(values["kinds"])
        and all(_is_int(kind, 0) and kind <= 65535 for kind in values["kinds"])
    )
