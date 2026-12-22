import argparse
import asyncio
import json
import os
import sys
from pathlib import Path

from ..nostr.net import UNIX_SOCKET_UNSUPPORTED, is_loopback_url, unix_sockets_supported
from .run import run
from .worker import FILTER_TYPES, Config, SetupError


def _positive(text: str) -> int:
    value = int(text)
    if value < 1:
        raise argparse.ArgumentTypeError("1 以上にする")
    return value


def _not_negative(text: str) -> float:
    value = float(text)
    if value < 0:
        raise argparse.ArgumentTypeError("0 以上にする")
    return value


def _kinds(text: str) -> tuple[int, ...]:
    kinds = tuple(int(part) for part in text.split(","))
    if not all(0 <= kind <= 65535 for kind in kinds):
        raise argparse.ArgumentTypeError("kind は 0 から 65535")
    return kinds


def build_parser() -> argparse.ArgumentParser:
    defaults = Config(url="")
    parser = argparse.ArgumentParser(prog="python -m tools.loadgen", description="負荷の生成")
    add = parser.add_argument
    add("--url", default=os.environ.get("RELAY_URL"), help="相手。省くと RELAY_URL")
    add("--connections", type=int, default=defaults.connections, help="購読する接続の数")
    add("--subscriptions", type=_positive, default=defaults.subscriptions, help="接続ごとの購読数")
    add("--filter", choices=FILTER_TYPES, default=defaults.filter, help="フィルターの型")
    add("--publishers", type=_positive, default=defaults.publishers, help="投稿する接続の数")
    add("--rate", type=_not_negative, default=defaults.rate, help="毎秒の件数。0 は送れるだけ")
    add("--duration", type=_not_negative, default=defaults.duration, help="送る秒数")
    add("--events", type=_positive, default=defaults.events, help="rate が 0 のときの用意の件数")
    add("--authors", type=_positive, default=defaults.authors, help="公開鍵の数")
    add("--tags", type=_positive, default=defaults.tags, help="t タグの値の数")
    add("--kinds", type=_kinds, default=defaults.kinds, help="kind（カンマ区切り）")
    add("--content-bytes", type=_positive, default=defaults.content_bytes, help="content の長さ")
    add("--in-flight", type=_positive, default=defaults.in_flight, help="OK を待てる件数")
    add("--drain-timeout", type=_not_negative, default=defaults.drain_timeout)
    add("--sign-processes", type=int, default=0, help="署名のプロセス数。0 は CPU の数")
    add("--compression", action="store_true", help="permessage-deflate を申し出る")
    add("--processes", type=_positive, default=defaults.processes, help="負荷を分けるプロセスの数")
    add("--unix-socket", help="Unix ドメインソケットのパス。--url はホスト名とパスに使う")
    add("--output", type=Path, help="結果の JSON を書くファイル。省くと標準出力")
    add("--allow-remote", action="store_true", help="ループバックでない相手への送信を許す")
    return parser


def main() -> int:
    parser = build_parser()
    args = vars(parser.parse_args())
    output, allow_remote = args.pop("output"), args.pop("allow_remote")
    if not args["url"]:
        parser.error("--url か RELAY_URL で相手を指定する")
    if args["unix_socket"] is not None:
        if not unix_sockets_supported():
            parser.error(f"{UNIX_SOCKET_UNSUPPORTED}。--unix-socket を外して TCP でつなぐ")
    elif not is_loopback_url(args["url"]) and not allow_remote:
        parser.error("相手がループバックではない。負荷をかけてよいリレーなら --allow-remote")
    try:
        report = asyncio.run(run(Config(**args)))
    except SetupError as error:
        print(f"loadgen: {error}", file=sys.stderr)
        return 1
    text = json.dumps(report, indent=2, ensure_ascii=False)
    if output:
        output.write_text(text + "\n", encoding="utf-8", newline="\n")
    else:
        print(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
