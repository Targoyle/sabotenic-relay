import json
import urllib.error
import urllib.request
from dataclasses import dataclass
from email.message import Message
from typing import Any
from urllib.parse import urlsplit, urlunsplit

MIME = "application/nostr+json"
ORIGIN_OF_BROWSER_CLIENT = "https://client.example"


@dataclass
class HttpResponse:
    status: int
    headers: Message
    body: bytes


def http_url(relay_url: str) -> str:
    parts = urlsplit(relay_url)
    scheme = {"ws": "http", "wss": "https"}[parts.scheme]
    return urlunsplit((scheme, parts.netloc, parts.path or "/", parts.query, ""))


def http_request(
    url: str,
    method: str,
    headers: dict[str, str],
    body: bytes | None = None,
    timeout: float = 5.0,
) -> HttpResponse:
    opener_without_proxy = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    request = urllib.request.Request(url, data=body, headers=headers, method=method)
    try:
        with opener_without_proxy.open(request, timeout=timeout) as response:
            return HttpResponse(response.status, response.headers, response.read())
    except urllib.error.HTTPError as error:
        with error:
            return HttpResponse(error.code, error.headers, error.read())


def http_get(url: str, headers: dict[str, str], timeout: float = 5.0) -> HttpResponse:
    return http_request(url, "GET", headers, timeout=timeout)


def request_relay_info(relay_url: str, timeout: float = 5.0) -> HttpResponse:
    headers = {"Accept": MIME, "Origin": ORIGIN_OF_BROWSER_CLIENT}
    return http_get(http_url(relay_url), headers, timeout)


def fetch_relay_info(relay_url: str, timeout: float = 5.0) -> dict[str, Any]:
    response = request_relay_info(relay_url, timeout)
    if response.status != 200:
        raise RuntimeError(f"NIP-11 の HTTP ステータスが異常: {response.status}")
    return json.loads(response.body)
