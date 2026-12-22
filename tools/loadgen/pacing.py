import asyncio
import time


async def reserve_slot(window: asyncio.Semaphore, deadline: float) -> bool:
    if not window.locked():
        return await window.acquire()
    try:
        async with asyncio.timeout(max(0.001, deadline - time.perf_counter()) + 1):
            return await window.acquire()
    except TimeoutError:
        return False
