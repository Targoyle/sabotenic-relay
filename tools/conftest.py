import asyncio
import inspect

import pytest

from .nostr.exchanges import recorded_exchanges

ASYNC_TEST_TIMEOUT_SECONDS = 30


def pytest_addoption(parser: pytest.Parser) -> None:
    group = parser.getgroup("sabotenic", "適合性テスト")
    group.addoption(
        "--relay-url",
        help="テスト対象リレーの URL（例: ws://127.0.0.1:7000）。省略時は RELAY_URL、"
        "それも未設定なら参照実装リレーを起動する",
    )
    group.addoption(
        "--service-url",
        help="対象リレーが自身の URL として設定している値（NIP-42 と NIP-62 の relay タグに使う）。"
        "省略時は RELAY_SERVICE_URL、それも未設定なら接続先の URL",
    )
    group.addoption(
        "--allow-remote",
        action="store_true",
        help="ループバック以外の接続先リレーへの接続を許可する（イベントが書き込まれる）",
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
    with recorded_exchanges() as exchanges:
        try:
            asyncio.run(_with_timeout(function(**arguments)))
        except (Exception, pytest.fail.Exception):
            pyfuncitem.add_report_section("call", "送受信したメッセージ", exchanges.describe())
            raise
    return True
