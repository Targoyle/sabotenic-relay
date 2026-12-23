import math
from collections.abc import Sequence

PERCENTILES = {"p50": 50.0, "p90": 90.0, "p99": 99.0, "p999": 99.9}


def percentile(ordered: Sequence[float], percent: float) -> float:
    if not ordered:
        raise ValueError("入力データが空")
    rank = math.ceil(percent / 100 * len(ordered))
    return ordered[min(len(ordered), max(1, rank)) - 1]


def summarize_ms(seconds: Sequence[float]) -> dict[str, float]:
    if not seconds:
        return {"count": 0}
    ordered = sorted(value * 1000 for value in seconds)
    summary = {"count": len(ordered), "mean": round(sum(ordered) / len(ordered), 3)}
    for name, percent in PERCENTILES.items():
        summary[name] = round(percentile(ordered, percent), 3)
    summary["max"] = round(ordered[-1], 3)
    return summary
