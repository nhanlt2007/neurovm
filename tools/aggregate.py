"""Validate downloaded Actions artifacts from one commit, then render release files."""
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import zipfile

from metrics import classify, PHASES, THRESHOLD_US

TARGETS = {"ubuntu-latest": "linux-x86_64", "ubuntu-24.04-arm": "linux-aarch64",
           "macos-latest": "macos-aarch64", "macos-15-intel": "macos-x86_64",
           "windows-latest": "windows-x86_64"}
VERSION = "0.8.0"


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
        for key, raw, transport in [
                ("resident_ipc","ipc_samples","socket_pair" if mac else "pipes"),
                ("pipe_control","pipe_control","pipes")]:
            if not mac and key == "pipe_control":
                continue
            ipc = data["jit"][key]
            assert ipc["transport"] == transport
            data[raw] = json.loads(archive.read(raw+".json"))
            validate(ipc, data[raw], data["jit"]["payloads"])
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


def render(result):
    table = ["# NeuroVM v"+VERSION, "",
             f"[Five-platform CI]({result['workflow']}) tested commit `{result['commit']}`.",
             "", "## End-to-end resident JIT",
             "", "The client times request encoding through complete JSON decoding. "
             "All latency columns use µs and show p95 / p99. Both must be strictly below "
             "100.000 µs to pass. Equality fails. All samples are retained.", "",
             "| Target | warm_ipc (µs) | Verdict | cold_jit (µs) | Verdict |",
             "| --- | ---: | --- | ---: | --- |"]
    for target, scores in result["summary"].items():
        row = [target]
        for key in PHASES:
            x = scores[key]
            row += [f"{x['p95_us']:.3f} / {x['p99_us']:.3f}", "PASS" if x["pass"] else "FAIL"]
        table.append("| "+" | ".join(row)+" |")
    table += ["", "Each platform includes 2626 repeated executions and 260 forced compilations "
              "in the same resident worker. The initial pass and static rejections are separate. "
              "macOS uses unnamed Unix socket pairs. Linux and Windows use pipes.", ""]
    for k in PHASES:
        table.append(f"- `{k}` passed on {result['passed_targets'][k]}/5 targets.")
    table += ["", "## Separate controls", "",
              "Each fresh CLI sample runs a new process from launch through exit. "
              "The Mac pipe control runs after the socket benchmark on the same binary. "
              "Runner scheduling and host load can vary.", "",
              "| Target | Fresh CLI (µs) | Pipe warm_ipc (µs) | Pipe cold_jit (µs) |",
              "| --- | ---: | ---: | ---: |"]
    for target, data in result["platforms"].items():
        cli = data["jit"]["cli_repeated"]["wall_us"]
        row = [target, f"{cli['p95']:.3f} / {cli['p99']:.3f}"]
        control = data["jit"].get("pipe_control")
        for key in PHASES:
            row.append(f"{control[key]['p95_us']:.3f} / {control[key]['p99_us']:.3f}"
                       if control else "—")
        table.append("| "+" | ".join(row)+" |")
    table += ["", "## Verification", "",
              "Each runner checked both binaries, 42 benchmark programs and MCP framing, deadlines "
              "and cancellation. The independent mutation suite is outside the score. "
              "On the 42 programs the expected split was 15 values, 16 static rejections "
              "and 11 runtime traps. All matched.", "",
              "The combined JSON includes raw samples, exceedance counts and per-binary SHA-256. "
              "Check each package against SHA256SUMS. The binaries have no publisher signature "
              "or notarization. No independent security audit was performed.", "",
              "[Methodology](https://github.com/nhanlt2007/neurovm/blob/v0.8.0/benchmarks/README.md) "
              "and [threat model](https://github.com/nhanlt2007/neurovm/blob/v0.8.0/THREAT_MODEL.md)."]
    return "\n".join(table)+"\n"


def main(folder, output, run):
    if not __debug__ or not run.isdecimal():
        raise ValueError("use enabled assertions and a numeric run ID")
    commit = subprocess.check_output(["git","rev-parse","HEAD"], text=True).strip()
    result = {"version":VERSION, "commit":commit, "threshold_us":THRESHOLD_US, "unit":"µs",
              "pass_if":"p95_us < threshold_us and p99_us < threshold_us",
              "workflow":f"https://github.com/nhanlt2007/neurovm/actions/runs/{run}",
              "summary":{}, "platforms":{}, "packages":{}}
    paths = []
    for runner,target in TARGETS.items():
        path, sha, data = package(folder/("release-"+runner),target,commit)
        paths.append(path)
        result["packages"][path.name] = sha
        result["platforms"][target] = data
        result["summary"][target] = {k:data["jit"]["resident_ipc"][k] for k in PHASES}
    result["passed_targets"] = {k:sum(row[k]["pass"] for row in result["summary"].values())
                                for k in PHASES}
    output.mkdir(exist_ok=True,parents=True)
    for path in paths:
        shutil.copyfile(path, output/path.name)
    report = output/f"neurovm-v{VERSION}-benchmarks.json"
    report.write_text(json.dumps(result,indent=2,allow_nan=False)+"\n",encoding="utf-8")
    checks = {**result["packages"],report.name:digest(report.read_bytes())}
    (output/"SHA256SUMS").write_text("".join(f"{checks[k]}  {k}\n" for k in sorted(checks)))
    assert {p.name for p in output.iterdir()} == set(checks) | {"SHA256SUMS"}
    print(render(result),end="")


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3])
