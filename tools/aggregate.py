"""Validate downloaded Actions artifacts from one commit, then render release files."""
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import zipfile

from metrics import classify, PHASES, THRESHOLD_US, ROUNDS, stability, ORDER, VERSIONS
from build_control import BASE, PREVIOUS

TARGETS = {"ubuntu-latest": "linux-x86_64", "ubuntu-24.04-arm": "linux-aarch64",
           "macos-latest": "macos-aarch64", "macos-15-intel": "macos-x86_64",
           "windows-latest": "windows-x86_64"}
VERSION = "0.10.1"


def digest(data):
    return hashlib.sha256(data).hexdigest()


def ranks(numbers):
    x = sorted(numbers)
    return {"n":len(x), **{f"p{k}": x[(k*len(x)+99)//100-1] for k in (50,95,99)}}


def validate(report, samples, programs):
    allowed = {i for i,row in enumerate(programs, 1)
               if not row["actual"].startswith("reject:")}
    assert len(allowed) == 26
    for phase, passes in (("initial",1), ("warm",101), ("unique",10)):
        rows = samples[phase]
        assert [s["case"] for s in rows] == list(range(1,43))*passes
        live = [s for s in rows if s["case"] in allowed]
        for s in rows:
            assert s["roundtrip_ns"]/1000 == s["roundtrip_us"]
            assert 0 <= s["engine_us"] <= s["roundtrip_us"] + 0.001
            assert (s["exec_us"] is not None) == (s["case"] in allowed)
            parts = [s[k] for k in ("verify_us","compile_us","exec_us") if s[k] is not None]
            assert min(parts) >= 0 and sum(parts) <= s["engine_us"] + 0.003
            assert (s["compile_us"] is None) == (phase == "warm" or s["case"] not in allowed)
        for key, group, field in (("all_us",rows,"roundtrip_us"),
                                  ("executed_us",live,"roundtrip_us"),
                                  ("engine_us",live,"engine_us")):
            assert ranks([s[field] for s in group]) == report[phase][key]
    for key, value in classify(samples,allowed).items():
        assert report[key] == value
    for key, phase in PHASES.items():
        result = report[key]
        q = report[phase]["executed_us"]
        assert result["pass"] == (max(q["p95"], q["p99"]) < THRESHOLD_US)
        assert all(result[f"p{k}_us"] == q[f"p{k}"] for k in (50,95,99))


def package(folder, target, commit):
    name = f"neurovm-v{VERSION}-{target}.zip"
    path = folder/name
    checksum = digest(path.read_bytes())
    assert (folder/"SHA256SUMS").read_text().strip() == f"{checksum}  {name}"
    data = json.loads((folder/"eval_report.json").read_bytes())
    assert data["os"]+"-"+data["arch"] == target and data["parity_mismatches"] == 0
    with zipfile.ZipFile(path) as archive:
        assert archive.testzip() is None
        assert json.loads(archive.read("eval_report.json")) == data
        assert archive.read("LICENSE").decode().replace("\r\n","\n") == Path("LICENSE").read_text()
        exe = "neurovm.exe" if target.startswith("windows") else "neurovm"
        assert set(data["sha256"]) == {exe, "interpreter/"+exe}
        files = set(data["sha256"]) | {"LICENSE","eval_report.json","ipc_samples.json"}
        mac = target.startswith("macos")
        if mac:
            files.add("pipe_control.json")
        assert sorted(archive.namelist()) == sorted(files | {"SHA256SUMS"})
        manifest = {k:h for h,k in (line.split("  ") for line in
                    archive.read("SHA256SUMS").decode().splitlines())}
        assert manifest == {k:digest(archive.read(k)) for k in files}
        assert all(manifest[k] == v for k,v in data["sha256"].items())
        jit = data["jit"]
        assert jit["control_commit"] == BASE and len(bytes.fromhex(jit["control_sha256"])) == 32
        data["ipc_samples"] = json.loads(archive.read("ipc_samples.json"))
        assert jit["previous_commit"] == PREVIOUS and len(bytes.fromhex(jit["previous_sha256"])) == 32
        assert jit["run_order"] == ORDER
        versions = set(VERSIONS)
        assert set(data["ipc_samples"]) == set(jit["ipc_runs"]) == set(jit["stability"]) == versions
        for version in versions:
            reports = jit["ipc_runs"][version]
            samples = data["ipc_samples"][version]
            assert len(reports) == len(samples) == ROUNDS
            for ipc,rows in zip(reports,samples):
                assert ipc["transport"] == ("socket_pair" if mac else "pipes")
                assert (ipc["client_worker_cpu_us"] is None) == target.startswith("windows")
                assert ("sparse_worker_cpu_us" in ipc) == mac
                assert ipc["launch_to_first_us"] >= rows["initial"][0]["roundtrip_us"]
                validate(ipc, rows, jit["payloads"])
            assert jit["stability"][version] == stability(reports)
        assert jit["resident_ipc"] == jit["ipc_runs"]["v"+VERSION][0]
        if mac:
            data["pipe_control"] = json.loads(archive.read("pipe_control.json"))
            assert jit["pipe_control"]["transport"] == "pipes"
            validate(jit["pipe_control"],data["pipe_control"],jit["payloads"])
    for report in (data, data["jit"], data["standalone_interpreter"]):
        assert report["source_commit"] == commit and report["version"] == VERSION
        assert not report["debug_assertions"] and report["cases"] == 42
        assert [report[k] for k in ("TP","FP","TN","FN","mismatches")] == [27,0,15,0,0]
        assert len(report["payloads"]) == 42
        for row in report["payloads"]:
            assert row["expected"] == row["actual"] and row["matched"]
            assert row["stable_resources"] and not row["failed_repeats"] and not row["failed_cold_runs"]
    cli = data["jit"]["cli_repeated"]
    assert len(cli["samples"]) == 260 and cli["samples"][:26] == data["jit"]["cli_samples"]
    for field in ("wall_us","elapsed_us","verify_us","exec_us","compile_us"):
        assert ranks([s[field] for s in cli["samples"]]) == cli[field]
    return path, checksum, data


def slow_rounds(samples):
    """Partition slow scored requests by the engine clock without changing ranks."""
    rows = []
    for number, phases in enumerate(samples, 1):
        row = {"round": number}
        for key, phase in PHASES.items():
            live = [r for r in phases[phase] if r["exec_us"] is not None]
            slow = [r for r in live if r["roundtrip_ns"] >= 1000 * THRESHOLD_US]
            engine = sum(r["engine_us"] >= THRESHOLD_US for r in slow)
            row[key] = {"n": len(live), "at_or_above_threshold": len(slow),
                        "engine_also_at_or_above": engine, "engine_below": len(slow)-engine}
        rows.append(row)
    return rows


def render(result):
    commit = result["commit"]
    groups = ("control","previous","summary")
    table = ["# NeuroVM v"+VERSION, "",
             f"[Five-platform CI]({result['workflow']}) tested commit `{result['commit']}`.",
             "", "## Resident JIT stability", "",
             "Each cell shows the highest p95 / highest p99 in µs across five fresh workers, "
             "then the number of rounds that passed. Both percentiles must be strictly "
             "below 100.000 µs in every round. The timer includes request encoding through "
             "complete JSON decoding. No slow samples were removed.", "",
             "| Target | warm_ipc | cold_jit | Warm + cold ≥ 100 µs, old → dev → new |",
             "| --- | ---: | ---: | ---: |"]
    def count(target):
        return sum(target[k]["at_or_above_threshold"] for k in PHASES)
    for target, scores in result["summary"].items():
        row = [target]
        for key in PHASES:
            x = scores[key]
            row.append(f"{x['worst_p95_us']:.3f} / {x['worst_p99_us']:.3f} ({x['passed_runs']}/{ROUNDS})")
        row.append(" → ".join(str(count(result[g][target])) for g in groups))
        table.append("| "+" | ".join(row)+" |")
    table += ["", "Each version has 13130 repeated executions or traps and 1300 forced "
              "compilations per target. Initial runs and static rejections are retained separately. "
              "v0.10.0, 6873db7 and v0.10.1 run in rotating order on the same machine using their respective "
              "clients and workers. macOS uses private socket pairs. Linux and Windows use pipes.", ""]
    table += ["| Build | Warm passes | Cold passes | Warm ≥ 100 µs | Cold ≥ 100 µs | Total ≥ 100 µs |",
              "| --- | ---: | ---: | ---: | ---: | ---: |"]
    for label in VERSIONS:
        warm, cold = (result["phase_totals"][label][key] for key in ("warm_ipc","cold_jit"))
        w, c = (x["at_or_above_threshold"] for x in (warm,cold))
        table.append(f"| {label} | {warm['passed_runs']}/25 | {cold['passed_runs']}/25 | "
                     f"{w}/65650 | {c}/6500 | {w+c}/72150 |")
    table += ["", "## Tail latencies by build", "",
              "Rows report the highest p95 / p99 in µs across the five rounds on each host. "
              "Columns follow the same order for both phases.", "",
              "| Target | Phase | v0.10.0 | 6873db7 | v0.10.1 |",
              "| --- | --- | ---: | ---: | ---: |"]
    for target in result["summary"]:
        for phase in PHASES:
            row = [target, phase]
            for group in groups:
                r = result[group][target][phase]
                row.append(f"{r['worst_p95_us']:.3f} / {r['worst_p99_us']:.3f} ({r['passed_runs']}/5)")
            table.append("| "+" | ".join(row)+" |")
    table += ["", "## CPU time and separate controls", "",
              "CPU columns show median µs per run for v0.10.0 → 6873db7 → v0.10.1. "
              "Burst includes the whole client and worker process tree for 4704 requests. "
              "Sparse measures only the worker for 128 requests spaced by 2 ms on macOS. "
              "Both include startup and shutdown. These are total CPU costs, including work "
              "other than polling. Windows uses blocking pipes and has no CPU reading here.", "",
              "| Target | Burst CPU | Sparse CPU | Fresh CLI p95 / p99 (µs) | Mac pipe warm p95 / p99 (µs) |",
              "| --- | ---: | ---: | ---: | ---: |"]
    for target, data in result["platforms"].items():
        cli = data["jit"]["cli_repeated"]["wall_us"]
        row = [target]
        for key in ("median_client_worker_cpu_us","median_sparse_worker_cpu_us"):
            row.append(" → ".join(str(result[k][target][key]) for k in groups)
                       if key in result["summary"][target] else "—")
        row.append(f"{cli['p95']:.3f} / {cli['p99']:.3f}")
        ctrl = data["jit"].get("pipe_control",{}).get("warm_ipc")
        row.append(f"{ctrl['p95_us']:.3f} / {ctrl['p99_us']:.3f}" if ctrl else "—")
        table.append("| "+" | ".join(row)+" |")
    table += ["", "## Changes and verification", "",
              "The worker reuses cleared bytecode buffers from retired main functions. "
              "Every forced compilation still emits a fresh native image. Unix socket readers "
              "reduce polling after repeated unsuccessful waits. The parser inlines three scopes "
              "and the loop verifier uses incremental closure for the induction guard. "
              "Each request still goes through full verification and resource checks.",
              "", "Both builds passed the 42-case checks and MCP tests on each runner. "
              "Each corpus run matched 15 values, 16 static rejections and 11 runtime traps. "
              "The combined JSON retains all IPC samples and per-binary SHA-256. "
              "Runner load can change between rounds. These observations do not guarantee deadlines. "
              "No independent audit, publisher signature or notarization is implied.", "",
              f"[Methodology](https://github.com/nhanlt2007/neurovm/blob/{commit}/benchmarks/README.md) "
              f"and [threat model](https://github.com/nhanlt2007/neurovm/blob/{commit}/THREAT_MODEL.md)."]
    return "\n".join(table)+"\n"


def main(folder, output, run):
    if not __debug__ or not run.isdecimal():
        raise ValueError("use enabled assertions and a numeric run ID")
    commit = subprocess.check_output(["git","rev-parse","HEAD"], text=True).strip()
    result = {"version":VERSION, "commit":commit, "threshold_us":THRESHOLD_US, "unit":"µs",
              "pass_if":"every round has p95_us < threshold_us and p99_us < threshold_us",
              "rounds":ROUNDS, "control_commit":BASE, "control":{},
              "previous_commit":PREVIOUS, "previous":{}, "run_order":ORDER,
              "workflow":f"https://github.com/nhanlt2007/neurovm/actions/runs/{run}",
              "summary":{}, "platforms":{}, "packages":{}}
    paths = []
    for runner,target in TARGETS.items():
        path, sha, data = package(folder/("release-"+runner),target,commit)
        paths.append(path)
        result["packages"][path.name] = sha
        data["slow_rounds"] = {}
        for version, samples in data["ipc_samples"].items():
            rows = slow_rounds(samples)
            for row, report in zip(rows, data["jit"]["ipc_runs"][version]):
                for phase in PHASES:
                    for field in ("n", "at_or_above_threshold"):
                        assert row[phase][field] == report[phase][field]
            data["slow_rounds"][version] = rows
        result["platforms"][target] = data
        result["summary"][target] = data["jit"]["stability"]["v"+VERSION]
        result["previous"][target] = data["jit"]["stability"]["v0.10.1-dev"]
        result["control"][target] = data["jit"]["stability"]["v0.10.0"]
    result["passed_targets"] = {k:sum(row[k]["pass"] for row in result["summary"].values())
                                for k in PHASES}
    result["phase_totals"] = {
        label: {phase: {key: sum(target[phase][key] for target in group.values())
                        for key in ("n","passed_runs","at_or_above_threshold")} for phase in PHASES}
        for label,group in zip(VERSIONS,(result["control"],result["previous"],result["summary"]))}
    result["cold_jit_25_of_25"] = result["phase_totals"]["v"+VERSION]["cold_jit"]["passed_runs"] == 25
    result["warm_ipc_25_of_25"] = result["phase_totals"]["v"+VERSION]["warm_ipc"]["passed_runs"] == 25
    result["both_25_of_25"] = result["cold_jit_25_of_25"] and result["warm_ipc_25_of_25"]
    output.mkdir(exist_ok=True,parents=True)
    for path in paths:
        shutil.copyfile(path, output/path.name)
    report = output/f"neurovm-v{VERSION}-benchmarks.json"
    report.write_text(json.dumps(result,separators=(",",":"),allow_nan=False)+"\n",encoding="utf-8")
    checks = {**result["packages"],report.name:digest(report.read_bytes())}
    (output/"SHA256SUMS").write_text("".join(f"{checks[k]}  {k}\n" for k in sorted(checks)))
    assert {p.name for p in output.iterdir()} == set(checks) | {"SHA256SUMS"}
    print(render(result),end="")


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3])
