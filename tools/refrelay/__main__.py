import argparse
import asyncio
import logging

from .server import run


def main() -> None:
    parser = argparse.ArgumentParser(
        prog="python -m tools.refrelay", description="参照実装リレー（127.0.0.1 で待ち受け）"
    )
    parser.add_argument(
        "--port", type=int, default=0, help="待ち受けポート（0 の場合は空きポートを自動選択）"
    )
    args = parser.parse_args()
    logging.basicConfig(level=logging.WARNING, format="%(levelname)s %(name)s: %(message)s")
    try:
        asyncio.run(run(args.port))
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
