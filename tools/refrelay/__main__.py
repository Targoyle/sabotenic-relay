import argparse
import asyncio
import logging

from .server import run


def main() -> None:
    parser = argparse.ArgumentParser(
        prog="python -m tools.refrelay", description="参照用のリレー（127.0.0.1 で待ち受ける）"
    )
    parser.add_argument("--port", type=int, default=0, help="0 なら空いているポートを選ぶ")
    args = parser.parse_args()
    logging.basicConfig(level=logging.WARNING, format="%(levelname)s %(name)s: %(message)s")
    try:
        asyncio.run(run(args.port))
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
