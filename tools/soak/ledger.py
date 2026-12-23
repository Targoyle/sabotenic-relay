from collections.abc import Iterable
from dataclasses import dataclass
from typing import Any

Event = dict[str, Any]


@dataclass(frozen=True)
class Plan:
    event: Event
    removes: tuple[str, ...] = ()
    is_stored: bool = True
    expires_at: int | None = None

    @property
    def id(self) -> str:
        return self.event["id"]


@dataclass(frozen=True)
class Mismatch:
    lost: list[str]
    revived: list[str]


class Ledger:
    def __init__(self) -> None:
        self.kept: dict[str, Event] = {}
        self.gone: dict[str, int] = {}
        self.expiring: dict[str, int] = {}
        self._at_stake: dict[str, dict[str, Event]] = {}

    def sending(self, plan: Plan) -> None:
        self._at_stake[plan.id] = {
            target: self.kept.pop(target) for target in plan.removes if target in self.kept
        }

    def accepted(self, plan: Plan) -> None:
        self._at_stake.pop(plan.id, None)
        for target in plan.removes:
            self.kept.pop(target, None)
            self.expiring.pop(target, None)
            self.gone.setdefault(target, len(self.gone))
        if plan.expires_at is not None:
            self.expiring[plan.id] = plan.expires_at
        elif plan.is_stored and plan.id not in self.gone:
            self.kept[plan.id] = plan.event

    def refused(self, plan: Plan) -> None:
        self.kept.update(self._at_stake.pop(plan.id, {}))

    def gone_before(self, moment: int, ids: Iterable[str]) -> list[str]:
        return [id_ for id_ in ids if self.gone.get(id_, moment) < moment]

    def expired_by(self, now: int) -> set[str]:
        return {id_ for id_, expires_at in self.expiring.items() if expires_at <= now}

    def compare(self, stored: Iterable[str], now: int) -> Mismatch:
        stored = set(stored)
        return Mismatch(
            lost=sorted(self.kept.keys() - stored),
            revived=sorted(stored & (self.gone.keys() | self.expired_by(now))),
        )
