import argparse
import asyncio
import json
import os
import sys
from pathlib import Path

from ..nostr.net import UNIX_SOCKET_UNSUPPORTED, is_loopback_url, unix_sockets_supported
from .events import CREATED_AT_ORDERS
from .queries import parse_weights
from .run import run
from .worker import FILTER_TYPES, Config, SetupError


def _positive(text: str) -> int:
    value = int(text)
    if value < 1:
        raise argparse.ArgumentTypeError("1 以上の整数を指定する")
    return value


def _not_negative(text: str) -> float:
    value = float(text)
    if value < 0:
        raise argparse.ArgumentTypeError("0 以上の値を指定する")
    return value


def _not_negative_int(text: str) -> int:
    value = int(text)
    if value < 0:
        raise argparse.ArgumentTypeError("0 以上の整数を指定する")
    return value


def _kinds(text: str) -> tuple[int, ...]:
    kinds = tuple(int(part) for part in text.split(","))
    if not all(0 <= kind <= 65535 for kind in kinds):
        raise argparse.ArgumentTypeError("kind は 0〜65535 の整数を指定する")
    return kinds


def _weights(text: str) -> tuple[tuple[str, float], ...]:
    try:
        return parse_weights(text)
    except ValueError as error:
        raise argparse.ArgumentTypeError(str(error)) from error


def build_parser() -> argparse.ArgumentParser:
    defaults = Config(url="")
    parser = argparse.ArgumentParser(prog="python -m tools.loadgen", description="負荷生成ツール")
    add = parser.add_argument
    add("--url", default=os.environ.get("RELAY_URL"), help="対象リレーの URL。省略時は RELAY_URL")
    add("--connections", type=int, default=defaults.connections, help="購読用の接続数")
    add(
        "--subscriptions",
        type=_positive,
        default=defaults.subscriptions,
        help="1 接続あたりの購読数",
    )
    add("--filter", choices=FILTER_TYPES, default=defaults.filter, help="フィルター種別")
    add("--publishers", type=_positive, default=defaults.publishers, help="投稿用の接続数")
    add(
        "--rate",
        type=_not_negative,
        default=defaults.rate,
        help="毎秒の送信件数（0 の場合は上限なし）",
    )
    add("--duration", type=_not_negative, default=defaults.duration, help="送信継続時間（秒）")
    add(
        "--events",
        type=_positive,
        default=defaults.events,
        help="--rate 0 または --fill 指定時の送信件数",
    )
    add("--authors", type=_positive, default=defaults.authors, help="使用する公開鍵の数")
    add("--tags", type=_positive, default=defaults.tags, help="t タグ値の種類数")
    add("--kinds", type=_kinds, default=defaults.kinds, help="送信する kind（カンマ区切り）")
    add(
        "--content-bytes", type=_positive, default=defaults.content_bytes, help="content のバイト長"
    )
    add(
        "--in-flight",
        type=_positive,
        default=defaults.in_flight,
        help="同時に OK 応答待ちにできる件数",
    )
    add("--drain-timeout", type=_not_negative, default=defaults.drain_timeout)
    add("--sign-processes", type=int, default=0, help="署名用プロセス数（0 の場合は CPU コア数）")
    add("--compression", action="store_true", help="permessage-deflate 圧縮をネゴシエートする")
    add(
        "--processes",
        type=_positive,
        default=defaults.processes,
        help="負荷生成を分散するプロセス数",
    )
    add("--unix-socket", help="Unix ドメインソケットのパス（--url はホスト名とパスの指定に使用）")
    add(
        "--created-at-spread",
        type=_not_negative_int,
        default=defaults.created_at_spread,
        help="created_at を現在時刻から遡って分散させる範囲（秒）",
    )
    add(
        "--created-at-order",
        choices=CREATED_AT_ORDERS,
        default=defaults.created_at_order,
        help=(
            "created_at の割り当て順（random は範囲内に無作為に分散、"
            "ascending は送信順に古い時刻から新しい時刻へ割り当てる）"
        ),
    )
    add(
        "--fill",
        action="store_true",
        help="事前投入モードでイベントを送信する（全件をメモリに保持しない）",
    )
    add(
        "--dataset",
        help="データセット定義ファイルのパス（--fill で書き出し、--queries で読み込み）",
    )
    add(
        "--queries",
        type=_weights,
        help="クエリ負荷の重み指定（mix または 種別[=重み] のカンマ区切り）",
    )
    add("--with-publish", action="store_true", help="クエリ実行と同時に購読および投稿も行う")
    add(
        "--query-connections",
        type=_positive,
        default=defaults.query_connections,
        help="クエリ用の接続数",
    )
    add(
        "--query-rate",
        type=_not_negative,
        default=defaults.query_rate,
        help="全体の毎秒 REQ 送信数（0 の場合は上限なし）",
    )
    add(
        "--query-in-flight",
        type=_positive,
        default=defaults.query_in_flight,
        help="1 接続あたりの同時 REQ 数",
    )
    add(
        "--query-count",
        type=_not_negative_int,
        default=defaults.query_count,
        help="総クエリ件数（0 の場合は --duration で決定）",
    )
    add(
        "--query-sample",
        type=_not_negative_int,
        default=defaults.query_sample,
        help="受信イベントを何件に 1 件検証するか（0 の場合は検証しない）",
    )
    add("--query-seed", type=int, default=defaults.query_seed, help="クエリ生成の乱数シード")
    add(
        "--home-window",
        type=_not_negative_int,
        default=defaults.home_window,
        help="home クエリの since を、データセットの最新時刻から何秒前にするか",
    )
    add("--output", type=Path, help="結果 JSON の出力先ファイル（省略時は標準出力）")
    add(
        "--allow-remote",
        action="store_true",
        help="ループバック以外の接続先リレーへの送信を許可する",
    )
    return parser


def _conflict(args: dict) -> str | None:
    if args["fill"] and args["queries"] is not None:
        return "--fill と --queries は同時には指定できない"
    if args["with_publish"] and args["queries"] is None:
        return "--with-publish は --queries と併用する必要がある"
    if (args["fill"] or args["queries"] is not None) and not args["dataset"]:
        return "--fill と --queries には --dataset の指定が必要"
    if args["dataset"] and not args["fill"] and args["queries"] is None:
        return "--dataset は --fill または --queries と併用する必要がある"
    if args["created_at_order"] == "ascending" and not args["fill"]:
        return "--created-at-order ascending は --fill と併用する必要がある"
    if args["created_at_order"] == "ascending" and not args["created_at_spread"]:
        return "--created-at-order ascending には 1 以上の --created-at-spread の指定が必要"
    return None


def main() -> int:
    parser = build_parser()
    args = vars(parser.parse_args())
    output, allow_remote = args.pop("output"), args.pop("allow_remote")
    if not args["url"]:
        parser.error("--url または RELAY_URL で対象リレーを指定する")
    conflict = _conflict(args)
    if conflict:
        parser.error(conflict)
    if args["unix_socket"] is not None:
        if not unix_sockets_supported():
            parser.error(
                f"{UNIX_SOCKET_UNSUPPORTED}。--unix-socket を外して TCP で接続してください"
            )
    elif not is_loopback_url(args["url"]) and not allow_remote:
        parser.error(
            "接続先がループバックではありません。"
            "負荷試験を許可するリレーであれば --allow-remote を指定してください"
        )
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
