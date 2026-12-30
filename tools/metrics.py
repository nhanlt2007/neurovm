"""Resident JIT latency contract. Keep the integer clock through classification."""
from math import ceil

THRESHOLD_US = 100
PHASES = {"warm_ipc": "warm", "cold_jit": "unique"}


def summarize(ns):
    if not ns or any(type(v) is not int or v < 0 for v in ns):
        raise ValueError("expected nonnegative integer nanoseconds")
    ordered = sorted(ns)
    ranks = {p: ordered[ceil(len(ns)*p/100)-1] for p in (50, 95, 99)}
    limit = THRESHOLD_US * 1000
    return {
        "n": len(ns),
        **{f"p{p}_us": t/1000 for p,t in ranks.items()},
        "at_or_above_threshold": sum(t >= limit for t in ns),
        "pass": ranks[95] < limit and ranks[99] < limit,
    }


def classify(phases, executable):
    return {"threshold_us": THRESHOLD_US, "unit": "µs",
            "pass_if": "p95_us < threshold_us and p99_us < threshold_us",
            **{name: summarize([x["roundtrip_ns"] for x in phases[key]
                                if x["case"] in executable])
               for name,key in PHASES.items()}}


def self_test():
    assert summarize([99999])["pass"]
    assert not summarize([100000])["pass"]
    assert not summarize([1]*98 + [100000, 100001])["pass"]
    tail = summarize([1]*99 + [1000000])
    assert tail["pass"] and tail["at_or_above_threshold"] == 1
