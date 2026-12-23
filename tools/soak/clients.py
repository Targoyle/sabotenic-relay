import asyncio
from collections.abc import Sequence
from typing import Any
from uuid import uuid4

from ..nostr.client import Message, Ok, Predicate, RelayClient
from ..nostr.event import Key, make_event
from ..nostr.nip86 import decode_response, encode_request, post_management_request
from ..nostr.nip98 import KIND_HTTP_AUTH, encode_authorization, payload_hash
from .ledger import Ledger, Plan
from .settings import CLIENT_ADDRESS_HEADER, SERVICE_URL


class DiscardingClient(RelayClient):
    async def recv(
        self, predicate: Predicate | None = None, timeout: float | None = None
    ) -> Message:
        deadline = self._deadline(timeout)
        while True:
            message = await self._read_message(deadline)
            if message is not None and (predicate is None or predicate(message)):
                return message


def headers_from(source: str) -> dict[str, str]:
    return {CLIENT_ADDRESS_HEADER: source}


async def open_client(url: str, source: str, timeout: float) -> DiscardingClient:
    return await DiscardingClient.open(
        url, timeout=timeout, compression=None, headers=headers_from(source)
    )


async def publish_plans(
    client: DiscardingClient, plans: Sequence[Plan], ledger: Ledger
) -> list[tuple[Plan, Ok]]:
    unanswered = {plan.id: plan for plan in plans}
    for plan in plans:
        ledger.sending(plan)
        await client.send(["EVENT", plan.event])
    answers = []
    while unanswered:
        message = await client.recv(
            lambda m: len(m) >= 4 and m[0] == "OK" and m[1] in unanswered,
        )
        plan = unanswered.pop(message[1])
        ok = Ok(message[2], message[3], message)
        if ok.accepted:
            ledger.accepted(plan)
        else:
            ledger.refused(plan)
        answers.append((plan, ok))
    return answers


class Admin:
    def __init__(self, url: str, key: Key, source: str) -> None:
        self._url = url
        self._key = key
        self._headers = headers_from(source)

    def _call(self, method: str, params: tuple[Any, ...]) -> Any:
        body = encode_request(method, params)
        tags = [
            ["u", SERVICE_URL],
            ["method", "POST"],
            ["payload", payload_hash(body)],
            ["nonce", uuid4().hex],
        ]
        authorization = encode_authorization(make_event(self._key, KIND_HTTP_AUTH, tags=tags))
        return decode_response(
            post_management_request(
                self._url, body, authorization, timeout=30.0, extra_headers=self._headers
            )
        )

    async def call(self, method: str, *params: Any) -> Any:
        return await asyncio.to_thread(self._call, method, params)

    async def ban_author(self, pubkey: str, ledger: Ledger) -> tuple[str, ...]:
        stored = tuple(id_ for id_, event in ledger.kept.items() if event["pubkey"] == pubkey)
        ban = Plan({"id": f"ban of {pubkey}"}, removes=stored, is_stored=False)
        ledger.sending(ban)
        await self.call("banpubkey", pubkey, "soak")
        ledger.accepted(ban)
        return stored
