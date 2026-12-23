import argparse
import asyncio
import logging

from ..nostr.event import HEX64, MAX_KIND
from ..nostr.negentropy import SMALLEST_FRAME_SIZE_LIMIT
from .access import Settings
from .server import run


def _kinds(text: str) -> frozenset[int]:
    kinds = frozenset(int(value) for value in text.split(","))
    if not all(0 <= kind <= MAX_KIND for kind in kinds):
        raise ValueError(text)
    return kinds


def _pubkey(text: str) -> str:
    if not HEX64.fullmatch(text):
        raise ValueError(text)
    return text


def main() -> None:
    parser = argparse.ArgumentParser(
        prog="python -m tools.refrelay", description="Reference relay listening on 127.0.0.1"
    )
    parser.add_argument("--port", type=int, default=0, help="listening port (0 picks a free one)")
    parser.add_argument(
        "--relay-url",
        action="append",
        default=[],
        help="additional URL accepted as this relay in relay tags (repeatable)",
    )
    parser.add_argument(
        "--auth-required",
        action="store_true",
        help="require NIP-42 authentication for every request and event",
    )
    parser.add_argument(
        "--auth-read-kinds",
        type=_kinds,
        default=frozenset(),
        metavar="KINDS",
        help="kinds served only to their authenticated author or p-tagged recipient",
    )
    parser.add_argument(
        "--auth-write-kinds",
        type=_kinds,
        default=frozenset(),
        metavar="KINDS",
        help="kinds accepted only from authenticated connections",
    )
    parser.add_argument(
        "--allow-pubkey",
        type=_pubkey,
        action="append",
        default=[],
        metavar="PUBKEY",
        help="only these authenticated keys pass the checks above (repeatable)",
    )
    parser.add_argument(
        "--sync-frame-size",
        type=int,
        default=Settings.sync_frame_size_limit,
        metavar="BYTES",
        help="largest Negentropy message to send, before hex encoding",
    )
    args = parser.parse_args()
    if args.sync_frame_size < SMALLEST_FRAME_SIZE_LIMIT:
        parser.error(f"--sync-frame-size must be at least {SMALLEST_FRAME_SIZE_LIMIT}")
    settings = Settings(
        relay_urls=tuple(args.relay_url),
        auth_required=args.auth_required,
        auth_read_kinds=args.auth_read_kinds,
        auth_write_kinds=args.auth_write_kinds,
        allowed_pubkeys=frozenset(args.allow_pubkey),
        sync_frame_size_limit=args.sync_frame_size,
    )
    logging.basicConfig(level=logging.WARNING, format="%(levelname)s %(name)s: %(message)s")
    try:
        asyncio.run(run(args.port, settings))
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
