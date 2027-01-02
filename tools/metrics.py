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
    test_round_gate()
    assert summarize([99999])["pass"]
    assert not summarize([100000])["pass"]
    assert not summarize([1]*98 + [100000, 100001])["pass"]
    tail = summarize([1]*99 + [1000000])
    assert tail["pass"] and tail["at_or_above_threshold"] == 1


ROUNDS = 5
# Every build occupies each position at least once. The old and new
# releases alternate which runs first in their pair.
VERSIONS = ("v0.10.0", "v0.10.1-dev", "v0.10.1")
ORDER = [[VERSIONS[i] for i in indices] for indices in
         [(0,1,2), (2,0,1), (1,0,2), (2,1,0), (0,2,1)]]


def stability(runs):
    """All runs must pass independently. Pool only counts, never percentiles."""
    if len(runs) != ROUNDS:
        raise ValueError("incomplete IPC series")
    result = {}
    for phase in PHASES:
        rows = [r[phase] for r in runs]
        result[phase] = {
            "n": sum(r["n"] for r in rows),
            "at_or_above_threshold": sum(r["at_or_above_threshold"] for r in rows),
            "passed_runs": sum(r["pass"] for r in rows),
            "pass": all(r["pass"] for r in rows),
            **{f"worst_p{k}_us": max(r[f"p{k}_us"] for r in rows) for k in (95,99)},
        }
    for key in ("client_worker_cpu_us","sparse_worker_cpu_us"):
        values = [r.get(key) for r in runs]
        if any(v is not None for v in values):
            if any(type(v) is not int or v <= 0 for v in values):
                raise ValueError("incomplete CPU data")
            result["median_"+key] = sorted(values)[ROUNDS//2]
    return result


def test_round_gate():
    good = {k: summarize([99999]) for k in PHASES}
    bad = dict(good, cold_jit=summarize([100000]))
    rows = [good] * (ROUNDS-1) + [bad]
    result = stability(rows)
    assert result["warm_ipc"]["pass"] and not result["cold_jit"]["pass"]
    assert result["cold_jit"]["passed_runs"] == ROUNDS-1
    assert result["cold_jit"]["worst_p99_us"] == 100
    assert result["cold_jit"]["at_or_above_threshold"] == 1
