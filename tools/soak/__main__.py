import argparse
import json
import sys
import tempfile
from pathlib import Path

from .crash import run_crashes
from .load import ACTORS
from .mixed import run_mixed
from .settings import ROOT, parse_changes

DEFAULT_BINARY = ROOT / ".build" / "cargo" / "debug" / "sabotenic-relay"
WORK_FOLDER = ROOT / ".build" / "soak"
EXIT_FAILED = 1
EXIT_UNSUPPORTED = 2


def positive(text: str) -> int:
    value = int(text)
    if value < 1:
        raise argparse.ArgumentTypeError("must be 1 or more")
    return value


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="python -m tools.soak",
        description="run the relay with every NIP enabled and check that it stays sound",
    )
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY, help="relay executable")
    parser.add_argument("--seed", type=int, default=1, help="seed of the random choices")
    parser.add_argument("--keep", action="store_true", help="keep the database and the log")
    modes = parser.add_subparsers(dest="mode", required=True)
    mixed = modes.add_parser("mixed", help="many kinds of clients at once")
    mixed.add_argument("--seconds", type=positive, default=60, help="length of the load")
    mixed.add_argument(
        "--only",
        action="append",
        default=[],
        choices=[name for name, _, _ in ACTORS],
        help="run only this kind of client; may be repeated",
    )
    mixed.add_argument(
        "--set",
        action="append",
        default=[],
        metavar="TABLE.KEY=VALUE",
        help="change a setting of the relay (TOML); may be repeated",
    )
    crash = modes.add_parser("crash", help="kill the relay while it writes, again and again")
    crash.add_argument("--rounds", type=positive, default=10, help="number of kills")
    return parser


def main() -> int:
    options = build_parser().parse_args()
    if not Path("/proc/self/status").exists():
        print("this tool reads /proc and only works on Linux", file=sys.stderr)
        return EXIT_UNSUPPORTED
    WORK_FOLDER.mkdir(parents=True, exist_ok=True)
    folder = Path(tempfile.mkdtemp(prefix=f"{options.mode}-", dir=WORK_FOLDER))
    binary = options.binary.resolve()
    if options.mode == "mixed":
        report = run_mixed(
            binary,
            folder,
            options.seconds,
            options.seed,
            only=options.only,
            changes=parse_changes(options.set),
        )
    else:
        report = run_crashes(binary, folder, options.rounds, options.seed)
    print(json.dumps(report, ensure_ascii=False, indent=2))
    if options.keep or report["failures"]:
        print(f"kept {folder}", file=sys.stderr)
    else:
        remove_folder(folder)
    return EXIT_FAILED if report["failures"] else 0


def remove_folder(folder: Path) -> None:
    for path in sorted(folder.rglob("*"), reverse=True):
        path.rmdir() if path.is_dir() else path.unlink()
    folder.rmdir()


if __name__ == "__main__":
    sys.exit(main())
