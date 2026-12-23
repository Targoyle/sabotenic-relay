import asyncio
import re
import time
from collections import Counter
from collections.abc import Awaitable, Iterable
from http.client import HTTPException
from pathlib import Path
from random import Random
from typing import Any

from websockets.exceptions import ConnectionClosed, InvalidHandshake

from ..nostr.event import Key
from .authors import (
    KIND_ARTICLE,
    KIND_NOTE,
    REPLACEABLE_KINDS,
    Author,
    mined_event,
    random_ideographs,
)
from .clients import Admin, DiscardingClient, open_client, publish_plans
from .ledger import Event, Ledger, Plan
from .mixed import SEGMENTS, ledger_problems
from .relay_process import RelayFailed, RelayProcess, count_warnings, problem_lines
from .settings import Tables, crash_tables, example_tables, to_toml

PATIENCE_SECONDS = 30.0
STOP_SECONDS = 20.0
SEARCH_READY = re.compile(r"opened the search index")
WAITING_FOR_REMOVAL = "events waiting for removal"
VANISHING = "public keys whose events are being erased"
ERASING_BANNED = "banned public keys whose events are being erased"
LEFT_TO_REMOVE = (WAITING_FOR_REMOVAL, VANISHING, ERASING_BANNED)
UNFINISHED_SEGMENTS = "search/*.unfinished"
WRITERS = 4
DOOMED_EVENTS = 150
TAGS_OF_DOOMED_EVENTS = 40
SEARCHED_NOTES = 40
IDS_PER_REQUEST = 400
REPOSTED_EVENTS = 10
SECONDS_UNTIL_NEW_AUTHORIZATION = 1.1
LOST_CONNECTION = (ConnectionClosed, InvalidHandshake, HTTPException, OSError, EOFError)


class Crasher:
    def __init__(self, relay: RelayProcess, tables: Tables, admin_key: Key, seed: int) -> None:
        self.relay = relay
        self.database = Path(tables["storage"]["path"])
        self.rng = Random(seed)
        self.ledger = Ledger()
        self.admin_key = admin_key
        self.authors = [
            Author(Key.from_label(f"crash author {n}"), self.rng, self.ledger)
            for n in range(WRITERS)
        ]
        self.searchable: dict[str, str] = {}
        self.banned: set[str] = set()
        self.removed: list[Event] = []
        self.failures: list[str] = []
        self.seen: Counter[str] = Counter()
        self.rounds: list[dict[str, Any]] = []

    async def client(self, source: str) -> DiscardingClient:
        return await open_client(self.relay.url, source, PATIENCE_SECONDS)

    def searchable_note(self, author: Author) -> tuple[Plan, str]:
        word = f"w{self.rng.getrandbits(60):015x}"
        text = f"{word} {random_ideographs(self.rng, self.rng.randint(50, 800))}"
        return author.note(text), word

    async def write(self, author: Author) -> None:
        async with await self.client("192.0.2.1") as client:
            while True:
                notes = [self.searchable_note(author) for _ in range(20)]
                plans = [plan for plan, _ in notes]
                plans.append(author.replacement(self.rng.choice(REPLACEABLE_KINDS)))
                plans.append(author.replacement(KIND_ARTICLE, f"article{self.rng.randint(0, 9)}"))
                plans.append(author.expiring(self.rng.randint(3, 6)))
                plans.append(author.deletion_of_recent_notes(5))
                answers = await publish_plans(client, plans, self.ledger)
                self.check_accepted(answers)
                self.searchable.update({plan.id: word for plan, word in notes})

    def check_accepted(self, answers: list[tuple[Plan, Any]]) -> None:
        now = time.time()
        for plan, ok in answers:
            if not ok.accepted and plan.expires_at is not None and plan.expires_at <= now:
                self.seen["events expired before they were stored"] += 1
                continue
            self.seen["events accepted" if ok.accepted else "events refused"] += 1
            if not ok.accepted:
                self.failures.append(f"kind {plan.event['kind']} was refused: {ok.message}")

    async def remove_many(self, removed: asyncio.Event) -> None:
        author = Author(Key.from_secret(self.rng.randbytes(32)), self.rng, self.ledger)
        async with await self.client("192.0.2.2") as client:
            doomed = []
            for _ in range(DOOMED_EVENTS):
                topics = [
                    ["t", f"{self.rng.getrandbits(80):020x}"] for _ in range(TAGS_OF_DOOMED_EVENTS)
                ]
                doomed.append(Plan(mined_event(author.key, KIND_NOTE, "doomed", topics)))
            doomed += [author.gift_wrap(author.key.pubkey) for _ in range(20)]
            self.check_accepted(await publish_plans(client, doomed, self.ledger))
            way = self.rng.choice(("vanish requests", "large deletion requests", "large bans"))
            self.seen[way] += 1
            if way == "large bans":
                admin = Admin(self.relay.url, self.admin_key, "192.0.2.8")
                await admin.ban_author(author.key.pubkey, self.ledger)
                self.banned.add(author.key.pubkey)
            else:
                own = [plan.id for plan in doomed if plan.event["pubkey"] == author.key.pubkey]
                request = (
                    author.vanish_request(plan.id for plan in doomed)
                    if way == "vanish requests"
                    else author.deletion(own)
                )
                self.check_accepted(await publish_plans(client, [request], self.ledger))
            self.removed.append(doomed[0].event)
            removed.set()

    async def ban(self) -> None:
        admin = Admin(self.relay.url, self.admin_key, "192.0.2.3")
        while True:
            pubkey = f"{self.rng.getrandbits(256):064x}"
            await admin.call("banpubkey", pubkey, "crash")
            self.banned.add(pubkey)

    async def write_until_killed(self) -> dict[str, Any]:
        removed = asyncio.Event()
        started_at = time.monotonic()
        waits_for_removal = self.rng.random() < 0.6
        tasks = [asyncio.create_task(self.until_lost(self.write(a))) for a in self.authors]
        tasks.append(asyncio.create_task(self.until_lost(self.remove_many(removed))))
        tasks.append(asyncio.create_task(self.until_lost(self.ban())))
        try:
            if waits_for_removal:
                await asyncio.wait_for(removed.wait(), PATIENCE_SECONDS)
                await asyncio.sleep(self.rng.uniform(0, 0.1))
            else:
                await asyncio.sleep(self.rng.uniform(0.2, 3))
        finally:
            self.relay.kill()
        await asyncio.wait_for(asyncio.gather(*tasks), PATIENCE_SECONDS)
        return {
            "killed": "after a removal was accepted" if waits_for_removal else "while writing",
            "seconds_until_killed": round(time.monotonic() - started_at, 2),
        }

    async def until_lost(self, work: Awaitable[None]) -> None:
        try:
            await work
        except TimeoutError:
            self.failures.append(f"no answer in {PATIENCE_SECONDS} seconds before the kill")
        except LOST_CONNECTION:
            self.seen["connections lost"] += 1

    def inspect_stopped(self) -> dict[str, Any]:
        problem = self.relay.database_problem()
        if problem is not None:
            self.failures.append(problem)
        figures = self.relay.database_figures()
        self.failures += ledger_problems(self.relay, self.ledger)
        unfinished = len(list(self.database.glob(UNFINISHED_SEGMENTS)))
        waiting = sum(figures[name] for name in LEFT_TO_REMOVE)
        self.seen["kills with removals left"] += waiting > 0
        self.seen["kills with an unfinished segment"] += unfinished > 0
        return {
            "events": figures["events"],
            "left_to_remove": waiting,
            "unfinished_segments": unfinished,
            "segments": len(list(self.database.glob(SEGMENTS))),
        }

    def report_log(self) -> None:
        self.failures += [f"log: {line}" for line in problem_lines(self.relay.log())]
        for line, count in count_warnings(self.relay.log()).items():
            self.seen[f"warning: {line}"] += count

    async def check_recovery(self) -> dict[str, Any]:
        started_at = time.monotonic()
        await self.check_stored_events()
        await self.check_reposts()
        await self.check_search()
        searched_at = time.monotonic()
        removal = await self.wait_for_removals()
        await self.check_banned()
        return {
            "seconds_until_searchable": round(searched_at - started_at, 2),
            "seconds_until_removed": round(removal, 2),
        }

    async def check_stored_events(self) -> None:
        ids = self.newest_and_others(self.ledger.kept, IDS_PER_REQUEST)
        gone = self.newest_and_others(self.ledger.gone, IDS_PER_REQUEST)
        async with await self.client("192.0.2.4") as client:
            kept = await client.req("kept", {"ids": ids}) if ids else []
            revived = await client.req("gone", {"ids": gone}) if gone else []
        restricted = {id_ for id_ in ids if self.ledger.kept[id_]["kind"] == 1059}
        missing = set(ids) - {event["id"] for event in kept} - restricted
        if missing:
            self.failures.append(f"accepted events were not returned: {sorted(missing)[:3]}")
        if revived:
            self.failures.append(f"removed events were returned: {revived[0]['id']}")

    def newest_and_others(self, ids: Iterable[str], count: int) -> list[str]:
        ids = list(ids)
        others = self.rng.sample(ids, min(count // 2, len(ids)))
        return list(dict.fromkeys([*ids[-count // 2 :], *others]))

    async def check_reposts(self) -> None:
        async with await self.client("192.0.2.7") as client:
            for event in self.removed[-REPOSTED_EVENTS:]:
                ok = await client.publish(event)
                if ok.accepted:
                    self.failures.append(f"a removed event was accepted again: {event['id']}")
                self.seen["removed events refused"] += not ok.accepted

    async def check_search(self) -> None:
        words = {id_: word for id_, word in self.searchable.items() if id_ in self.ledger.kept}
        deadline = time.monotonic() + PATIENCE_SECONDS
        async with await self.client("192.0.2.5") as client:
            for id_ in self.newest_and_others(words, SEARCHED_NOTES * 2):
                while not await self.is_found(client, id_, words[id_]):
                    if time.monotonic() > deadline:
                        self.failures.append(f"a stored event was not searchable: {id_}")
                        return
                    await asyncio.sleep(0.1)
                self.seen["events found by search"] += 1

    async def is_found(self, client: DiscardingClient, id_: str, word: str) -> bool:
        events = await client.req("search", {"search": word, "limit": 5})
        return [event["id"] for event in events] == [id_]

    async def wait_for_removals(self) -> float:
        started_at = time.monotonic()
        while time.monotonic() < started_at + PATIENCE_SECONDS:
            figures = await asyncio.to_thread(self.relay.database_figures)
            if not any(figures[name] for name in LEFT_TO_REMOVE):
                return time.monotonic() - started_at
            await asyncio.sleep(0.1)
        self.failures.append("removals did not finish after the restart")
        return time.monotonic() - started_at

    async def check_banned(self) -> None:
        await asyncio.sleep(SECONDS_UNTIL_NEW_AUTHORIZATION)
        admin = Admin(self.relay.url, self.admin_key, "192.0.2.6")
        listed = {entry["pubkey"] for entry in await admin.call("listbannedpubkeys")}
        lost = self.banned - listed
        if lost:
            self.failures.append(f"{len(lost)} changes by the management API were lost")

    def start_and_interrupt_the_recovery(self) -> None:
        self.relay.launch()
        time.sleep(self.rng.uniform(0, 0.4))
        self.relay.kill()
        self.report_log()
        self.seen["kills during the start"] += 1

    def run_round(self) -> None:
        if self.rng.random() < 0.4:
            self.start_and_interrupt_the_recovery()
        self.relay.start()
        self.relay.wait_for_line(SEARCH_READY, PATIENCE_SECONDS)
        recovered = asyncio.run(self.check_recovery())
        written = asyncio.run(self.write_until_killed())
        self.report_log()
        self.rounds.append({**recovered, **written, **self.inspect_stopped()})

    def finish(self) -> None:
        self.relay.start()
        asyncio.run(self.check_recovery())
        exit_code = self.relay.terminate(STOP_SECONDS)
        if exit_code != 0:
            self.failures.append(f"exit status after SIGTERM: {exit_code}")
        self.report_log()
        self.inspect_stopped()


def run_crashes(binary: Path, folder: Path, rounds: int, seed: int) -> dict[str, Any]:
    admin_key = Key.from_label("soak administrator")
    tables = crash_tables(example_tables(), folder, admin_key.pubkey)
    config = folder / "relay.toml"
    config.write_text(to_toml(tables), encoding="utf-8")
    relay = RelayProcess(binary, config, folder / "relay.log")
    crasher = Crasher(relay, tables, admin_key, seed)
    try:
        relay.generate_key(Path(tables["server"]["secret_key_file"]))
        for _ in range(rounds):
            crasher.run_round()
        crasher.finish()
    except (RelayFailed, *LOST_CONNECTION, TimeoutError) as error:
        crasher.failures.append(f"{type(error).__name__}: {error}")
    finally:
        relay.kill()
    if not crasher.seen["kills with removals left"]:
        crasher.failures.append("never happened: a kill with removals left")
    return {
        "failures": crasher.failures,
        "seed": seed,
        "events_that_must_be_stored": len(crasher.ledger.kept),
        "events_that_must_be_gone": len(crasher.ledger.gone),
        "banned_pubkeys": len(crasher.banned),
        "seen": dict(crasher.seen),
        "rounds": crasher.rounds,
    }
