import asyncio
import contextlib
import itertools
import time
import unicodedata
from collections import Counter, defaultdict, deque
from collections.abc import AsyncIterator, Awaitable, Callable, Collection
from random import Random
from typing import Any

from websockets.exceptions import ConnectionClosed, InvalidHandshake

from ..nostr.client import Closed, ProtocolError, SyncRefused
from ..nostr.event import Key
from ..nostr.negentropy import Item, NegentropyClient, item_of
from ..nostr.nip42 import make_auth_event
from ..nostr.nip59 import KIND_GIFT_WRAP
from ..nostr.nip77 import synchronize
from ..nostr.nip86 import ManagementError
from ..refrelay.filters import matches, parse_filter
from .authors import (
    KIND_APP_DATA,
    KIND_ARTICLE,
    KIND_DRAFT,
    KIND_LARGE_EPHEMERAL,
    KIND_NOTE,
    KIND_REACTION,
    TOPICS,
    WORDS,
    Author,
    broken_event,
    mined_event,
    mixed_batch,
)
from .clients import Admin, DiscardingClient, open_client, publish_plans
from .hostile import (
    BROKEN_FRAMES,
    GARBAGE_BEFORE_UPGRADE,
    ODD_MESSAGES,
    SMALL_RECEIVE_BUFFER,
    RawConnection,
    frame,
    frame_head,
    message,
    mutated,
    raw_connection,
)
from .ledger import Event, Ledger, Plan
from .settings import SERVICE_URL

NOTES_BEFORE_A_BAN = 20
PATIENCE_SECONDS = 20.0
PROBE_INTERVAL_SECONDS = 0.25
LISTING_SECONDS = 1.0
MOST_REPORTED_FAULTS = 40
BATCH_SIZE = 20
PUBLIC_KINDS = [0, KIND_NOTE, 3, KIND_REACTION, 10_002, KIND_ARTICLE]
KNOWN_PREFIXES = {
    "auth-required",
    "blocked",
    "closed",
    "duplicate",
    "error",
    "invalid",
    "pow",
    "rate-limited",
    "restricted",
    "unsupported",
}
INTERRUPTIONS = (ConnectionClosed, InvalidHandshake, OSError, EOFError)
MOST_MESSAGE_CHARACTERS = 20_000

Act = Callable[["Load", int], Awaitable[None]]


def prefix_of(reason: str) -> str:
    return reason.partition(":")[0]


def reason_of(error: BaseException) -> str:
    if isinstance(error, ConnectionClosed) and error.rcvd is not None:
        return f"closed with {error.rcvd.code} {error.rcvd.reason}".rstrip()
    return type(error).__name__


def random_hex(rng: Random) -> str:
    return f"{rng.getrandbits(256):064x}"


def folded(text: str) -> str:
    return unicodedata.normalize("NFKC", text).casefold()


class Load:
    def __init__(self, address: str, admin_key: Key, seconds: float, seed: int) -> None:
        self.address = address
        self.url = f"ws://{address}"
        self.admin_key = admin_key
        self.ledger = Ledger()
        self.rng = Random(seed)
        self.deadline = time.monotonic() + seconds
        self.counts: Counter[str] = Counter()
        self.faults: list[str] = []
        self.probe_seconds: list[float] = []
        self.search_seconds: list[float] = []
        self.readers = [Key.from_label(f"soak recipient {n}") for n in range(4)]
        self.recipients = [key.pubkey for key in self.readers]
        self.private_authors = [Author(key, self.rng, self.ledger) for key in self.readers]
        self._subscriptions = 0
        self._listed_at = 0.0
        self._listed: dict[int, list[Event]] = {}

    def is_running(self) -> bool:
        return time.monotonic() < self.deadline

    def note(self, what: str, amount: int = 1) -> None:
        self.counts[what] += amount

    def fault(self, text: str) -> None:
        self.note("faults")
        if len(self.faults) < MOST_REPORTED_FAULTS:
            self.faults.append(text[:500])

    def new_subscription(self) -> str:
        self._subscriptions += 1
        return f"soak{self._subscriptions}"

    def refusal(self, what: str, reason: str) -> None:
        prefix = prefix_of(reason)
        self.note(f"{what} refused: {prefix}")
        if prefix not in KNOWN_PREFIXES:
            self.fault(f"{what} was refused with an unknown prefix: {reason}")

    @contextlib.asynccontextmanager
    async def client(self, source: str) -> AsyncIterator[DiscardingClient]:
        client = await open_client(self.url, source, PATIENCE_SECONDS)
        try:
            yield client
        finally:
            await client.close()

    def kept_of(self, kind: int) -> list[Event]:
        if time.monotonic() > self._listed_at + LISTING_SECONDS:
            self._listed = defaultdict(list)
            for event in self.ledger.kept.values():
                self._listed[event["kind"]].append(event)
            self._listed_at = time.monotonic()
        return self._listed.get(kind, [])

    def some_kept(self, count: int, *kinds: int) -> list[Event]:
        events = [event for kind in kinds for event in self.kept_of(kind)]
        chosen = self.rng.sample(events, min(count, len(events)))
        return [event for event in chosen if event["id"] in self.ledger.kept]


async def keep_acting(load: Load, name: str, act: Act, index: int) -> None:
    while load.is_running():
        try:
            await act(load, index)
        except TimeoutError:
            load.fault(f"{name}: no answer in {PATIENCE_SECONDS} seconds")
        except INTERRUPTIONS as error:
            load.note(f"{name} interrupted: {reason_of(error)}")
            await asyncio.sleep(0.2)
        except (Closed, ProtocolError, ManagementError, ValueError) as error:
            load.fault(f"{name}: {type(error).__name__}: {error}")


async def publish(load: Load, client: DiscardingClient, plans: list[Plan]) -> None:
    for plan, ok in await publish_plans(client, plans, load.ledger):
        if ok.accepted:
            load.note(f"kind {plan.event['kind']} accepted")
        else:
            load.refusal(f"kind {plan.event['kind']}", ok.message)


async def publisher(load: Load, index: int) -> None:
    author = Author(Key.from_label(f"soak author {index}"), load.rng, load.ledger)
    source = f"192.0.2.{10 + index}"
    async with load.client(source) as client:
        while load.is_running():
            await publish(load, client, mixed_batch(author, load.recipients, BATCH_SIZE))
            event = broken_event(author)
            ok = await client.publish(event)
            if ok.accepted:
                load.fault(f"an event with a broken id was accepted: {event['id']}")
            else:
                load.refusal("broken event", ok.message)


async def vanishing_author(load: Load, index: int) -> None:
    author = Author(Key.from_secret(load.rng.randbytes(32)), load.rng, load.ledger)
    async with load.client(f"192.0.2.{30 + index}") as client:
        plans = [author.note() for _ in range(load.rng.randint(20, 100))]
        plans += [author.gift_wrap(author.key.pubkey) for _ in range(20)]
        await publish(load, client, plans)
        await publish(load, client, [author.vanish_request(plan.id for plan in plans)])
        again = plans[0]
        if again.id in load.ledger.gone:
            ok = await client.publish(again.event)
            if ok.accepted:
                load.fault(f"an event covered by a vanish request was accepted: {again.id}")
            load.note("vanished events refused")
    await asyncio.sleep(load.rng.uniform(0.5, 2))


def many_value_filters(load: Load) -> list[dict[str, Any]]:
    rng = load.rng
    kept = load.some_kept(300, KIND_NOTE)
    match rng.randrange(6):
        case 0:
            known = [event["pubkey"] for event in kept[:20]]
            unknown = [random_hex(rng) for _ in range(rng.randint(400, 850))]
            return [{"authors": sorted({*known, *unknown}), "kinds": PUBLIC_KINDS, "limit": 200}]
        case 1:
            topics = [*TOPICS, *(random_hex(rng) for _ in range(rng.randint(300, 700)))]
            return [{"#t": topics, "limit": 300}]
        case 2:
            return [{"kinds": [rng.choice(PUBLIC_KINDS)], "limit": 500}]
        case 3:
            return [{"limit": 500}]
        case 4:
            return [{"#p": [random_hex(rng)], "limit": 50} for _ in range(9)]
        case _:
            authors = [event["pubkey"] for event in kept[:8]] or [random_hex(rng)]
            return [
                {"authors": authors, "kinds": [kind], "limit": 100, "since": 1} for kind in (1, 7)
            ]


async def request(
    load: Load,
    client: DiscardingClient,
    filters: list[dict[str, Any]],
    *,
    stays_open: str | None = None,
) -> list[Event] | None:
    subscription = stays_open or load.new_subscription()
    moment = len(load.ledger.gone)
    try:
        events = await client.req(subscription, *filters)
    except Closed as error:
        load.refusal("REQ", error.message)
        return None
    load.note("REQ answered")
    load.note("events read", len(events))
    ids = [event["id"] for event in events]
    if len(set(ids)) != len(ids):
        load.fault(f"an event was returned twice for {filters}")
    revived = load.ledger.gone_before(moment, ids)
    if revived:
        load.fault(f"removed events were returned: {revived[:3]}")
    if stays_open is None:
        await client.close_subscription(subscription)
    return events


async def reader(load: Load, index: int) -> None:
    opened: deque[str] = deque()
    async with load.client(f"198.51.100.{10 + index // 2}") as client:
        for _ in range(200):
            if not load.is_running():
                return
            filters = many_value_filters(load)
            opened.append(load.new_subscription())
            events = await request(load, client, filters, stays_open=opened[-1])
            parsed = [parse_filter(filter_) for filter_ in filters]
            for event in events or ():
                if not any(matches(filter_, event) for filter_ in parsed):
                    load.fault(f"an event outside of the filter was returned: {event['id']}")
            while len(opened) > load.rng.randint(6, 18):
                await client.close_subscription(opened.popleft())


async def finder(load: Load, _index: int) -> None:
    async with load.client("198.51.100.40") as client:
        while load.is_running():
            wanted = load.some_kept(200, KIND_NOTE, KIND_ARTICLE)
            events = await request(load, client, [{"ids": [event["id"] for event in wanted]}])
            if events is not None:
                missing = {event["id"] for event in wanted} & load.ledger.kept.keys()
                missing -= {event["id"] for event in events}
                if missing:
                    load.fault(f"stored events were not returned: {sorted(missing)[:3]}")
                load.note("kept events found", len(events))
            await asyncio.sleep(0.2)


async def searcher(load: Load, index: int) -> None:
    async with load.client(f"198.51.100.{50 + index}") as client:
        while load.is_running():
            word = load.rng.choice(WORDS)
            filter_ = {"search": word, "limit": load.rng.choice((20, 500))}
            started_at = time.monotonic()
            events = await request(load, client, [filter_])
            if events is not None:
                load.search_seconds.append(time.monotonic() - started_at)
            for event in events or ():
                if folded(word) not in folded(event["content"]):
                    load.fault(f"a search for {word} returned {event['id']}")
            if events:
                load.note("searches with results")
            await asyncio.sleep(0.05)


async def counter(load: Load, index: int) -> None:
    async with load.client(f"198.51.100.{60 + index}") as client:
        while load.is_running():
            targets = load.some_kept(1, KIND_NOTE)
            filters: list[dict[str, Any]] = [
                {"kinds": [KIND_NOTE]},
                {"authors": [event["pubkey"] for event in targets]},
                {},
            ]
            with_sketch = load.rng.random() < 0.5
            filter_ = load.rng.choice(filters)
            if with_sketch and targets:
                filter_ = {"kinds": [KIND_REACTION], "#p": [targets[0]["pubkey"]]}
            try:
                result = await client.count("count", filter_)
            except Closed as error:
                load.refusal("COUNT", error.message)
            else:
                load.note("COUNT answered")
                if with_sketch and targets:
                    if "hll" not in result:
                        load.fault(f"COUNT returned no hll: {result}")
                    load.note("COUNT with hll answered")
            await asyncio.sleep(0.05)


def items_kept(load: Load, author: str) -> list[Item]:
    return [
        item_of(event)
        for event in load.kept_of(KIND_NOTE)
        if event["pubkey"] == author and event["id"] in load.ledger.kept
    ]


async def syncer(load: Load, index: int) -> None:
    author = Key.from_label(f"soak author {index}").pubkey
    async with load.client(f"198.51.100.{70 + index}") as client:
        while load.is_running():
            filter_ = {"authors": [author], "kinds": [KIND_NOTE]}
            items = items_kept(load, author)
            local = load.rng.sample(items, len(items) // 2)
            try:
                if load.rng.random() < 0.3:
                    everything = NegentropyClient([]).initiate()
                    for number in range(load.rng.randint(1, 9)):
                        await client.neg_open(f"left{number}", {}, everything)
                    load.note("syncs left open")
                    if load.rng.random() < 0.5:
                        return
                difference = await synchronize(client, "sync", filter_, local)
            except SyncRefused as error:
                load.refusal("NEG-OPEN", error.reason)
                await asyncio.sleep(0.2)
                continue
            load.note("syncs finished")
            unknown = difference.have & load.ledger.kept.keys()
            if unknown:
                load.fault(f"the relay did not know stored events: {sorted(unknown)[:3]}")
            await asyncio.sleep(0.1)


async def private_reader(load: Load, index: int) -> None:
    key = load.readers[index % len(load.readers)]
    author = load.private_authors[index % len(load.readers)]
    wraps = [{"kinds": [KIND_GIFT_WRAP], "#p": [key.pubkey], "limit": 200}]
    async with load.client(f"198.51.100.{80 + index}") as client:
        try:
            await client.req("wraps", *wraps)
        except Closed as error:
            load.refusal("REQ before AUTH", error.message)
        else:
            load.fault("gift wraps were readable without authentication")
        challenge = await client.wait_for_challenge()
        wrong = await client.send_auth(make_auth_event(key, SERVICE_URL, challenge + "0"))
        if wrong.accepted:
            load.fault("AUTH with a wrong challenge was accepted")
        ok = await client.authenticate(key, SERVICE_URL)
        if not ok.accepted:
            load.refusal("AUTH", ok.message)
            return
        load.note("AUTH accepted")
        for _ in range(load.rng.randint(1, 10)):
            events = await request(load, client, wraps)
            if any(["p", key.pubkey] not in event["tags"] for event in events or ()):
                load.fault("a gift wrap for another recipient was returned")
            load.note("gift wraps read", len(events or ()))
            private = [
                Plan(mined_event(key, KIND_NOTE, "protected", [["-"]])),
                author.replacement(KIND_APP_DATA, f"app{load.rng.randrange(5)}{index}"),
                author.replacement(KIND_DRAFT, f"draft{load.rng.randrange(5)}{index}"),
            ]
            await publish(load, client, private)
            await asyncio.sleep(0.1)
            if not load.is_running():
                return


async def administrator(load: Load, _index: int) -> None:
    admin = Admin(load.url, load.admin_key, "203.0.113.1")
    author = Author(Key.from_secret(load.rng.randbytes(32)), load.rng, load.ledger)
    blocked_source = f"203.0.113.{load.rng.randint(100, 200)}"
    async with load.client("203.0.113.2") as client, load.client(blocked_source) as doomed:
        await publish(load, client, [author.note() for _ in range(NOTES_BEFORE_A_BAN)])
        erased = await admin.ban_author(author.key.pubkey, load.ledger)
        if erased and await request(load, client, [{"ids": list(erased)}]) == []:
            load.note("rounds of events erased by banpubkey")
        ok = await client.publish(author.note().event)
        if ok.accepted:
            load.fault("an event of a banned public key was accepted")
        await admin.call("unbanpubkey", author.key.pubkey)
        await publish(load, client, [author.note()])
        banned = author.note()
        await admin.call("banevent", banned.id, "soak")
        if (await client.publish(banned.event)).accepted:
            load.fault("a banned event was accepted")
        await admin.call("disallowkind", 4242)
        await admin.call("allowkind", 4242)
        await admin.call("changerelayname", f"soak {load.rng.randrange(1000)}")
        if banned.id not in {entry["id"] for entry in await admin.call("listbannedevents")}:
            load.fault("a banned event is not in the list")
        await admin.call("blockip", blocked_source, "soak")
        try:
            while True:
                await doomed.recv(timeout=PATIENCE_SECONDS)
        except ConnectionClosed:
            load.note("connections closed by blockip")
        await admin.call("unblockip", blocked_source)
        load.note("rounds of the management API")
    await asyncio.sleep(0.5)


async def upgraded(load: Load, raw: RawConnection, source: str) -> bool:
    if await raw.upgrade(source):
        return True
    load.note("raw connections refused")
    return False


async def slow_reader(load: Load, index: int) -> None:
    source = f"203.0.113.{10 + index}"
    async with raw_connection(load.address, SMALL_RECEIVE_BUFFER) as raw:
        if not await upgraded(load, raw, source):
            await asyncio.sleep(0.5)
            return
        for number in range(6):
            await raw.send(message("REQ", f"slow{number}", {"limit": 500, "since": number}))
        await raw.send(message("REQ", "large", {"kinds": [KIND_LARGE_EPHEMERAL]}))
        until = time.monotonic() + load.rng.uniform(2, 12)
        reads_a_little = index % 2 == 0
        while time.monotonic() < until and load.is_running():
            if reads_a_little and not await raw.reader.read(512):
                load.note("slow readers cut by the relay")
                return
            await asyncio.sleep(0.1)
        load.note("slow readers finished")


async def abrupt_connection(load: Load, index: int) -> None:
    rng = load.rng
    source = f"203.0.113.{30 + index}"
    author = Author(Key.from_label(f"soak abrupt {index}"), rng, load.ledger)
    async with raw_connection(load.address) as raw:
        step = rng.randrange(11)
        load.note(f"abrupt ending {step}")
        if step == 0:
            return
        if step == 1:
            await raw.send(b"GET / HTTP/1.1\r\nHost: relay.example\r\n")
            if rng.random() < 0.2 and not await raw.is_closed_within(PATIENCE_SECONDS):
                load.fault("an unfinished HTTP request was not timed out")
            return
        if not await upgraded(load, raw, source):
            await asyncio.sleep(0.2)
            return
        everything = {"limit": 500}
        match step:
            case 2:
                await raw.send(frame_head(60_000, 1) + bytes(30_000))
            case 3:
                await raw.send(frame_head(60_000, 1) + bytes(100))
                if rng.random() < 0.2 and not await raw.is_closed_within(PATIENCE_SECONDS):
                    load.fault("an unfinished message was not timed out")
            case 4:
                await raw.send(message("REQ", "all", everything))
                await asyncio.sleep(rng.uniform(0, 0.05))
            case 5:
                plan = author.note()
                load.ledger.sending(plan)
                await raw.send(message("EVENT", plan.event))
            case 6:
                await raw.send(frame(b'["REQ","s",', fin=False) + frame(b"", 9))
                raw.writer.write_eof()
                if not await raw.is_closed_within(PATIENCE_SECONDS):
                    load.fault("a half closed connection was not closed")
            case 7:
                everything = NegentropyClient([]).initiate().hex()
                await raw.send(message("NEG-OPEN", "n", {}, everything))
                await asyncio.sleep(rng.uniform(0, 0.05))
            case 8:
                values = [random_hex(rng) for _ in range(900)]
                for number in range(5):
                    await raw.send(message("REQ", f"s{number}", {"authors": values}))
                await asyncio.sleep(rng.uniform(0, 0.01))
            case 9:
                await raw.send(message("COUNT", "c", {}))
            case _:
                for number in range(5):
                    await raw.send(message("REQ", "same", everything))
                    await raw.send(message("CLOSE", "same") if number % 2 else b"")
    await asyncio.sleep(0.02)


async def garbage_sender(load: Load, index: int) -> None:
    rng = load.rng
    async with raw_connection(load.address) as raw:
        if rng.random() < 0.3:
            await raw.send(rng.choice(GARBAGE_BEFORE_UPGRADE))
            what = "bytes that are not an upgrade request"
        else:
            if not await upgraded(load, raw, f"203.0.113.{50 + index}"):
                await asyncio.sleep(0.2)
                return
            await raw.send(rng.choice(BROKEN_FRAMES)(rng))
            what = "broken frames"
        if await raw.is_closed_within(PATIENCE_SECONDS + 5):
            load.note(f"closed after {what}")
        else:
            load.fault(f"the connection stayed open after {what}")


async def odd_message_sender(load: Load, index: int) -> None:
    rng = load.rng
    author = Author(Key.from_label(f"soak odd {index}"), rng, load.ledger)
    everything = NegentropyClient([]).initiate().hex()
    async with load.client(f"203.0.113.{60 + index}") as client:
        while load.is_running():
            valid = [
                ["EVENT", author.note().event],
                ["REQ", "s", {"authors": [random_hex(rng)], "kinds": [1], "#t": ["x"]}],
                ["COUNT", "s", {"kinds": [1], "#e": [random_hex(rng)]}],
                ["NEG-OPEN", "s", {"kinds": [1]}, everything],
                ["AUTH", make_auth_event(author.key, SERVICE_URL, client.challenge or "")],
            ]
            for text in rng.sample(ODD_MESSAGES, 10):
                await client.send_raw(text)
            for _ in range(20):
                await client.send_raw(mutated(rng, rng.choice(valid))[:MOST_MESSAGE_CHARACTERS])
            await client.send_raw(rng.randbytes(rng.randint(0, 2000)))
            load.note("odd messages sent", 31)
            await request(load, client, [{"limit": 1}])
            await asyncio.sleep(0.2)


async def crowd(load: Load, _index: int) -> None:
    opened = []
    try:
        for _ in range(60):
            try:
                opened.append(await open_client(load.url, "203.0.113.99", PATIENCE_SECONDS))
            except InvalidHandshake:
                load.note("connections refused by a limit")
        await asyncio.sleep(1)
    finally:
        for client in opened:
            await client.close()
    await asyncio.sleep(4)


async def probe(load: Load, _index: int) -> None:
    author = Author(Key.from_label("soak probe"), load.rng, load.ledger)
    topic = f"probe{random_hex(load.rng)[:12]}"
    async with load.client("192.0.2.1") as client, load.client("192.0.2.2") as listener:
        await listener.req("live", {"#t": [topic], "limit": 1})
        for number in itertools.count():
            if not load.is_running():
                return
            started_at = time.monotonic()
            plan = Plan(mined_event(author.key, KIND_NOTE, f"probe {number}", [["t", topic]]))
            ((_, ok),) = await publish_plans(client, [plan], load.ledger)
            if not ok.accepted:
                load.fault(f"an event of the probe was refused: {ok.message}")
                continue
            while (await listener.next_event("live"))["id"] != plan.id:
                pass
            events = await request(load, client, [{"ids": [plan.id]}])
            if events is not None and [event["id"] for event in events] != [plan.id]:
                load.fault("an event of the probe was not returned")
            load.probe_seconds.append(time.monotonic() - started_at)
            await asyncio.sleep(PROBE_INTERVAL_SECONDS)


async def supervised_probe(load: Load, index: int) -> None:
    try:
        await probe(load, index)
    except TimeoutError:
        raise
    except INTERRUPTIONS as error:
        load.fault(f"the relay cut the connection of the probe: {error}")


ACTORS: tuple[tuple[str, Act, int], ...] = (
    ("probe", supervised_probe, 1),
    ("publisher", publisher, 6),
    ("vanishing author", vanishing_author, 2),
    ("reader", reader, 10),
    ("finder", finder, 1),
    ("searcher", searcher, 2),
    ("counter", counter, 2),
    ("syncer", syncer, 4),
    ("private reader", private_reader, 4),
    ("administrator", administrator, 1),
    ("slow reader", slow_reader, 14),
    ("abrupt connection", abrupt_connection, 8),
    ("garbage sender", garbage_sender, 6),
    ("odd message sender", odd_message_sender, 3),
    ("crowd", crowd, 1),
)

NEEDED = (
    "kind 1 accepted",
    "kind 5 accepted",
    "kind 62 accepted",
    "kind 1059 accepted",
    "kind 20001 accepted",
    "kind 30023 accepted",
    "kind 30078 accepted",
    "vanished events refused",
    "broken event refused: invalid",
    "REQ answered",
    "REQ before AUTH refused: auth-required",
    "AUTH accepted",
    "gift wraps read",
    "kept events found",
    "searches with results",
    "COUNT with hll answered",
    "syncs finished",
    "syncs left open",
    "rounds of the management API",
    "rounds of events erased by banpubkey",
    "connections closed by blockip",
    "slow readers finished",
    "closed after broken frames",
    "closed after bytes that are not an upgrade request",
    "odd messages sent",
    "connections refused by a limit",
)


async def run_load(load: Load, grace_seconds: float, only: Collection[str] = ()) -> None:
    tasks = [
        asyncio.create_task(keep_acting(load, name, act, index))
        for name, act, count in ACTORS
        if not only or name in only
        for index in range(count)
    ]
    remaining = max(0.0, load.deadline - time.monotonic())
    done, late = await asyncio.wait(tasks, timeout=remaining + grace_seconds)
    for task in late:
        task.cancel()
    await asyncio.gather(*late, return_exceptions=True)
    if late:
        load.fault(f"{len(late)} clients did not finish in {grace_seconds} seconds")
    for task in done:
        task.result()
    if not only:
        load.faults += [f"never happened: {what}" for what in NEEDED if load.counts[what] == 0]
