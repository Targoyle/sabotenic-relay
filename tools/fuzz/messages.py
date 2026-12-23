import re
from collections import Counter
from itertools import takewhile
from random import Random
from typing import Any

from ..nostr.event import is_utf8_encodable
from ..refrelay.filters import FilterError, matches, parse_filter
from .corpus import CROWD, READABLE_KINDS, Corpus, dump, fit, mutate, mutate_text
from .wire import Finding, Peer, Target, is_answer

SILENT = re.compile(r'[ \t\r\n]*\[[ \t\r\n]*"(?:CLOSE|NEG-CLOSE)"')
MOST_RETURNED = 500
PLAIN_KINDS = {1, 2, 6, 7, 16, 40, 41, 1018, 1984, 9734, 9735, 9999, 40000, 65534, 65535}


def _stored_events(name: str, received: list[list[Any]]) -> list[dict[str, Any]]:
    before_end = takewhile(lambda reply: reply[:2] != ["EOSE", name], received)
    return [reply[2] for reply in before_end if reply[:2] == ["EVENT", name]]


def _check_events(message: list[Any], received: list[list[Any]]) -> None:
    if message[0] != "REQ" or any("search" in raw for raw in message[2:]):
        return
    try:
        filters = [parse_filter(raw) for raw in message[2:]]
    except FilterError:
        return
    found = _stored_events(message[1], received)
    ids = [event["id"] for event in found]
    times = [event["created_at"] for event in found]
    if len(set(ids)) != len(ids):
        raise Finding(f"保存済みのイベントが重複している: {dump(message)[:400]}")
    if len(filters) == 1 and times != sorted(times, reverse=True):
        raise Finding(f"保存済みのイベントが新しい順でない: {dump(message)[:400]}")
    for event in found:
        if not any(matches(filter_, event) for filter_ in filters):
            raise Finding(f"条件に合わないイベントを返した: {dump(message)[:400]}")


def _check_identifier(message: list[Any], final: list[list[Any]]) -> None:
    expected = message[1]["id"] if message[0] in ("EVENT", "AUTH") else message[1]
    if final and expected not in [reply[1] for reply in final]:
        raise Finding(f"応答の ID が {expected!r} ではない: {final[0]!r:.300}")


def _check_against_crowd(message: list[Any], received: list[list[Any]], corpus: Corpus) -> None:
    if message[0] not in ("REQ", "COUNT") or message[2].get("authors") != [CROWD.pubkey]:
        return
    if len(message) != 3 or not set(message[2].get("kinds", [4])) <= set(READABLE_KINDS):
        return
    if any(reply[0] == "CLOSED" for reply in received):
        return
    filter_ = parse_filter(message[2])
    chosen = [event for event in corpus.crowd if matches(filter_, event)]
    if message[0] == "COUNT":
        counted = [reply[2]["count"] for reply in received if reply[0] == "COUNT"]
        if counted != [len(chosen)]:
            raise Finding(f"件数が異なる: {counted}、正しくは {len(chosen)}: {dump(message)[:400]}")
        return
    chosen.sort(key=lambda event: (-event["created_at"], event["id"]))
    limit = MOST_RETURNED if filter_.limit is None else min(filter_.limit, MOST_RETURNED)
    found = _stored_events(message[1], received)
    if found != chosen[:limit]:
        raise Finding(
            f"結果が {len(found)} 件で、正しい {len(chosen[:limit])} 件と異なる: {dump(message)[:400]}"
        )


async def _check_stored(peer: Peer, event: dict[str, Any], reply: list[Any]) -> None:
    if reply[2:] != [True, ""] or event["kind"] not in PLAIN_KINDS:
        return
    if any(tag and tag[0] in ("expiration", "-") for tag in event["tags"]):
        return
    peer.send_text(dump(["REQ", "stored", {"ids": [event["id"]]}]))
    received = await peer.settle(1)
    found = [message[2] for message in received if message[0] == "EVENT" and message[1] == "stored"]
    closed = [message for message in received if message[0] == "CLOSED"]
    peer.send_text(dump(["CLOSE", "stored"]))
    if not closed and found != [event]:
        raise Finding(f"保存したイベントが同じ内容で返らない: {dump(event)[:600]}")


async def fuzz_messages(target: Target, random: Random, source: str, corpus: Corpus) -> int:
    peer = await Peer.open(target, source)
    sent = Counter[str]()
    answered = Counter[str]()
    extra = 0
    rounds = random.choice([5, 20, 40])
    for number in range(rounds):
        message = corpus.valid_message(peer.challenge)
        is_valid = random.random() < 0.5
        text = dump(message)
        if not is_valid:
            text = mutate(random, message) if random.random() < 0.7 else mutate_text(random, text)
        text = fit(text)
        if not is_utf8_encodable(text):
            continue
        is_valid = is_valid and text == dump(message)
        if is_valid and message[0] in ("EVENT", "AUTH"):
            sent[message[1]["id"]] += 1
        peer.send_text(text)
        wanted = 0 if SILENT.match(text) else 1
        try:
            received = await peer.settle(wanted)
        except Finding as finding:
            raise Finding(f"{finding}、{number} 番目のメッセージ: {text[:600]}") from None
        final = [reply for reply in received if is_answer(reply)]
        extra += max(0, len(final) - 1)
        for reply in final:
            if reply[0] == "OK":
                answered[reply[1]] += 1
        if is_valid:
            _check_events(message, received)
            _check_against_crowd(message, received, corpus)
            _check_identifier(message, final)
            if message[0] == "EVENT" and final[0][0] == "OK":
                await _check_stored(peer, message[1], final[0])
    for reply in await peer.settle():
        if reply[0] == "OK":
            answered[reply[1]] += 1
    for event_id, count in sent.items():
        if answered[event_id] != count:
            raise Finding(f"EVENT {count} 件に OK が {answered[event_id]} 件: {event_id}")
    if random.random() < 0.5:
        await peer.finish()
    else:
        peer.abort()
    return rounds
