from typing import Any

from ..nostr.event import Key, make_event
from ..nostr.nip86 import decode_response, encode_request, post_management_request
from ..nostr.nip98 import KIND_HTTP_AUTH, encode_authorization, payload_hash
from .helpers import unique_text


class Admin:
    def __init__(self, relay_url: str, service_url: str, key: Key):
        self.relay_url = relay_url
        self.service_url = service_url
        self.key = key

    def tags(self, body: bytes) -> list[list[str]]:
        return [
            ["u", self.service_url],
            ["method", "POST"],
            ["payload", payload_hash(body)],
            ["nonce", unique_text()],
        ]

    def post(self, body: bytes, event: dict[str, Any] | None = None):
        event = event or make_event(self.key, kind=KIND_HTTP_AUTH, tags=self.tags(body))
        return post_management_request(self.relay_url, body, encode_authorization(event))

    def call(self, method: str, *params: Any) -> Any:
        return decode_response(self.post(encode_request(method, params)))

    def listed(self, method: str, name: str) -> dict[str, str | None]:
        return {entry[name]: entry.get("reason") for entry in self.call(method)}
