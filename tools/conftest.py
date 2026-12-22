import asyncio
import inspect

import pytest

ASYNC_TEST_TIMEOUT_SECONDS = 30


def pytest_addoption(parser: pytest.Parser) -> None:
    group = parser.getgroup("sabotenic", "適合性の検査")
    group.addoption(
        "--relay-url",
        help="検査する相手（例：ws://127.0.0.1:7000）。省くと RELAY_URL、"
        "それも無ければ参照用のリレーを起動する",
    )
    group.addoption(
        "--allow-remote",
        action="store_true",
        help="ループバックでない相手への接続を許す（相手にイベントを書き込む）",
    )


async def _with_timeout(coroutine) -> None:
    async with asyncio.timeout(ASYNC_TEST_TIMEOUT_SECONDS):
        await coroutine


@pytest.hookimpl(tryfirst=True)
def pytest_pyfunc_call(pyfuncitem: pytest.Function) -> bool | None:
    function = pyfuncitem.obj
    if not inspect.iscoroutinefunction(function):
        return None
    names = pyfuncitem._fixtureinfo.argnames
    arguments = {name: pyfuncitem.funcargs[name] for name in names}
    asyncio.run(_with_timeout(function(**arguments)))
    return True
