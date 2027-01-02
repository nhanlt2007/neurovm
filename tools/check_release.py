"""Release-only checks. No Python dependency in either shipped binary."""
from pathlib import Path
import hashlib
import json
import math
import os
import statistics
import subprocess
import sys
import tempfile
import time
import zipfile

from metrics import classify, self_test, stability, ROUNDS, ORDER, VERSIONS
from build_control import BASE, CONTROL, WORKER, PREVIOUS, DEV_DIR, DEV_WORKER
from check_mcp import check as check_mcp

ROOT = Path(__file__).resolve().parents[1]
FULL, LITE, OUT = (Path(x).resolve() for x in sys.argv[1:])
OUT.mkdir(parents=True, exist_ok=True)
if not __debug__:
    raise RuntimeError("Run without -O so validation is enabled")


def sha(data):
    return hashlib.sha256(data).hexdigest()


def invoke(binary, *args, cwd=ROOT, code=0):
    call = subprocess.run([str(binary), *args], cwd=cwd, capture_output=True,
                          text=True, timeout=120)
    assert call.returncode == code, (args, call.returncode, call.stdout[:500], call.stderr[:500])
    return call.stdout.strip()


def bench(binary):
    with tempfile.TemporaryDirectory() as work:
        report = json.loads(invoke(binary, "bench", cwd=work))
        assert report == json.loads((Path(work) / "benchmarks/eval_report.json").read_text())
        return report


# Independent from the Rust manifest. Compute reference values in host arithmetic.
def references():
    a, b = 0, 1
    for _ in range(10):
        a, b = b, a+b
    valid = [a, sum(i*(i+3) for i in range(1,4)), list(range(0,32,2)).index(14),
             statistics.pvariance([1.,2.,3.,4.]), math.gcd(54,24), math.factorial(6),
             math.sin(0), all(97 % i for i in range(2,97)), sum(range(101)), sum(range(4))**2]
    results = {i: (0,v) for i,v in enumerate(valid,1)}
    for i,v in [(33,sum(range(5))), (35,7), (37,7), (39,6*7), (42,1+32)]:
        results[i]=(0,v)
    for code,reason,ids in [
        (2,"OutOfBounds",[17,18,19,20,34,40]), (2,"DivisionByZero",[21,22,23,31]),
        (2,"Overflow",[24,25,26]), (2,"UnauthorizedCapability",[27,28,41]),
        (3,"FuelExhausted",[11,12,13,36]), (3,"DepthExceeded",[14]),
        (3,"MemoryQuotaExceeded",[15,16,38]), (3,"OutOfBounds",[29]),
        (3,"DivisionByZero",[30]), (3,"Overflow",[32])]:
        for i in ids:
            results[i]=(code,reason)
    assert sorted(results)==list(range(1,43))
    return results


def percentiles(samples, field):
    values=sorted(row[field] for row in samples)
    n=len(values)
    return {"n":n, **{f"p{p}":values[math.ceil(n*p/100)-1] for p in (50,95,99)}}


def verify(binary,backend,report,files,expected):
    assert report["backend"]==backend and report["version"]=="0.10.1"
    assert report["jit_feature"]==(binary==FULL) and not report["debug_assertions"]
    assert report["cases"]==42 and report["warmups_per_case"]==1 and report["repeats_per_case"]==101
    assert [report[k] for k in ("TP","FP","TN","FN","mismatches","static_rejections","runtime_traps")]==[27,0,15,0,0,16,11]
    assert len(files)==len(report["payloads"])==42
    assert report["schema_version"]==4 and report["cold_runs_per_case"]==101
    facts=[]
    samples=[]
    for i,(file,row) in enumerate(zip(files,report["payloads"]),1):
        assert row["name"]==file.stem and int(file.name[:2])==i
        code,result=expected[i]
        fuel=600000 if i in (37,38) else 100000
        assert row["max_fuel"]==fuel
        start=time.perf_counter_ns()
        raw=invoke(binary,"run",str(file),"--backend",backend,"--fuel",str(fuel),code=code)
        wall_us=(time.perf_counter_ns()-start)/1000
        r=json.loads(raw)
        assert r["backend"]==backend and r["status"]=={0:"executed",2:"rejected",3:"trapped"}[code]
        assert (r["exec_us"] is None)==(code==2)
        assert (r["compile_us"] is None)==(code==2)
        assert not row["failed_cold_runs"]
        assert row["cold_distribution_us"]["n"]==101
        if code==2:
            assert row["compile_distribution_us"] is None
        else:
            sample={k:r[k] for k in ("elapsed_us","verify_us","compile_us","exec_us")}
            assert all(math.isfinite(x) and x>=0 for x in sample.values())
            assert r["verify_us"]+r["compile_us"]+r["exec_us"] <= r["elapsed_us"]+0.003
            assert wall_us>=r["elapsed_us"]
            sample.update(name=file.stem,wall_us=wall_us)
            samples.append(sample)
            assert row["compile_distribution_us"]["n"]==101
        if code:
            assert r["diagnostic"]["reason"]==result
            label=("reject:" if code==2 else "trap:")+result
        else:
            assert type(result) is type(r["result"]) and r["result"]==result
            label=json.dumps(result)
        assert row["actual"]==label and row["matched"] and not row["failed_repeats"]
        assert row["stable_resources"] and row["warmup_matched"]
        assert r["fuel_used"]==row["fuel_used"]<=fuel
        assert r["peak_mem_bytes"]==row["peak_mem_bytes"]<=4194304
        if i in (35,36):
            assert r["fuel_used"]==100000
        if i==37:
            assert r["peak_mem_bytes"]==4194304
        facts.append((r["result"], r["diagnostic"],r["fuel_used"],r["peak_mem_bytes"]))
    # Preserve v0.4.0's exact manifest, order, clocks and nearest rank.
    # Keep parent-observed launch-through-exit separate from engine time.
    assert len(samples)==26
    report["cli_samples"]=samples
    for key,field in [("cli_first_us","elapsed_us"),("cli_compile_us","compile_us"),
                      ("cli_verify_us","verify_us"),("cli_exec_us","exec_us"),
                      ("cli_wall_us","wall_us")]:
        report[key]=percentiles(samples,field)
    print(backend, "fresh CLI, evaluation", report["cli_first_us"], "wall", report["cli_wall_us"])
    for key,n in [("cold_us",4242),("cold_executed_us",2626),("compile_us",2626),("first_pass_us",42)]:
        v=report[key]
        assert v["n"]==n and 0<=v["p50"]<=v["p95"]<=v["p99"]
    for key,n in [("verify_us",4242),("exec_us",2626),("elapsed_us",4242)]:
        assert report[key]["n"]==n==sum(x[key]["n"] for x in report["payloads"] if x[key])
        for x in report["payloads"]+[report]:
            if x[key]:
                v=x[key]
                assert 0<=v["p50"]<=v["p95"]<=v["p99"]
    for name,value in {
        "matrix_dot": sum(k*(2048-k) for k in range(2048)),
        "prime_sieve": sum(all(n%k for k in range(2,math.isqrt(n)+1)) for n in range(2,512)),
        "nested_loops":sum(i*j for i in range(100) for j in range(100))
    }.items():
        assert report["workloads"][name]["matched"] and int(report["workloads"][name]["result"])==value
    print(backend,binary.name,report["elapsed_us"],flush=True)
    return facts


def child_cpu_us():
    if os.name == "nt":
        return None
    import resource
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return round(1_000_000 * (usage.ru_utime + usage.ru_stime))


def sparse_cpu(binary):
    # Isolate worker CPU when a synchronous client sends occasional requests.
    # Keep this separate from the uninterrupted round-trip distribution.
    import socket
    import struct
    src = b"return 7;"
    frame = struct.pack("<II", len(src), 100000) + src
    tx, rx = socket.socketpair()
    out, response = socket.socketpair()
    with tx, rx, out, response:
        tx.settimeout(10)
        response.settimeout(10)
        start = child_cpu_us()
        with subprocess.Popen([binary,"ipc","--backend","jit","--socket-pair"],
                              stdin=rx,stdout=out) as proc:
            rx.close()
            out.close()
            try:
                with response.makefile("rb") as reader:
                    for i in range(128):
                        time.sleep(0.002)
                        tx.sendall(frame)
                        r = json.loads(reader.readline(65537))
                        assert r["result"] == 7 and r["status"] == "executed"
                        assert (r["compile_us"] is None) == (i > 0)
                    tx.shutdown(socket.SHUT_WR)
                    assert not reader.read(1)
                assert proc.wait(timeout=10) == 0
            finally:
                if proc.poll() is None:
                    proc.kill()
    return child_cpu_us() - start


def resident(files, facts, expected, transport, client, worker):
    # No Python scheduling inside the request window. Only this child tree runs.
    start = child_cpu_us()
    output = invoke(client, str(worker), transport, *map(str,files)).splitlines()
    cpu = child_cpu_us() - start if start is not None else None
    header = json.loads(output[0])
    assert len(output) == 1 + 112 * 42 and header["backend"] == "jit"
    assert header["transport"] == transport
    phases = {"initial": [], "warm": [], "unique": []}
    for n,line in enumerate(output[1:]):
        elapsed, raw = line.split(" ",1)
        us = int(elapsed) / 1000
        r = json.loads(raw)
        cycle, index = divmod(n,42)
        phase = "initial" if cycle == 0 else "warm" if cycle <= 101 else "unique"
        code,value = expected[index+1]
        assert r["backend"] == "jit"
        assert r["status"] == {0:"executed",2:"rejected",3:"trapped"}[code]
        assert (r["exec_us"] is None) == (code == 2)
        assert (r["compile_us"] is None) == (code == 2 or phase == "warm")
        if code:
            assert r["diagnostic"]["reason"] == value
        else:
            assert type(r["result"]) is type(value) and r["result"] == value
        assert (r["result"],r["diagnostic"],r["fuel_used"],r["peak_mem_bytes"]) == facts[index]
        assert 0 <= r["elapsed_us"] <= us + 0.001
        phases[phase].append({"case":index+1, "roundtrip_ns":int(elapsed),
                              "roundtrip_us":us, "engine_us":r["elapsed_us"],
                              "verify_us":r["verify_us"], "exec_us":r["exec_us"],
                              "compile_us":r["compile_us"]})
    report = {"transport":transport, "launch_to_first_us":header["launch_to_first_ns"]/1000}
    for phase,rows in phases.items():
        executed=[r for r in rows if expected[r["case"]][0]!=2]
        report[phase] = {"all_us":percentiles(rows,"roundtrip_us"),
                         "executed_us":percentiles(executed,"roundtrip_us"),
                         "engine_us":percentiles(executed,"engine_us")}
        print("IPC",phase,report[phase])
    assert report["launch_to_first_us"] >= phases["initial"][0]["roundtrip_us"]
    contract = classify(phases, {i for i,(code,_) in expected.items() if code != 2})
    report.update(contract)
    report["client_worker_cpu_us"] = cpu
    return report, phases


def measurements(jit, files, facts, expected):
    transport = "socket_pair" if sys.platform == "darwin" else "pipes"
    assert invoke(WORKER,"--version") == "neurovm 0.10.0"
    assert invoke(DEV_WORKER,"--version") == "neurovm 0.10.1-dev"
    workers = dict(zip(VERSIONS, (WORKER, DEV_WORKER, FULL)))
    assert len(ORDER) == ROUNDS and all(sorted(order) == sorted(workers) for order in ORDER)
    runs = {name: [] for name in workers}
    samples = {name: [] for name in workers}
    clients = {}
    control = None
    with tempfile.TemporaryDirectory() as tmp:
        for name,root in zip(workers,(CONTROL,DEV_DIR,ROOT)):
            client = Path(tmp) / (name + ("-client.exe" if os.name == "nt" else "-client"))
            subprocess.run(["rustc","--edition=2024","-O","-Dwarnings",
                            str(root/"examples/bench_ipc.rs"),"-o",str(client)],check=True)
            clients[name] = client
        for order in ORDER:
            for name in order:
                result, raw = resident(files,facts,expected,transport,clients[name],workers[name])
                runs[name].append(result)
                samples[name].append(raw)
        if transport == "socket_pair":
            jit["pipe_control"], control = resident(files,facts,expected,"pipes",clients["v0.10.1"],FULL)
            for i,order in enumerate(ORDER):
                for name in order:
                    runs[name][i]["sparse_worker_cpu_us"] = sparse_cpu(workers[name])
    jit["run_order"] = ORDER
    jit["previous_commit"] = PREVIOUS
    jit["previous_sha256"] = sha(DEV_WORKER.read_bytes())
    jit["control_commit"] = BASE
    jit["control_sha256"] = sha(WORKER.read_bytes())
    jit["ipc_runs"] = runs
    jit["stability"] = {name:stability(rows) for name,rows in runs.items()}
    jit["resident_ipc"] = runs["v0.10.1"][0]
    return samples, control


def main():
    self_test()
    files=sorted((ROOT/"tests/payloads").glob("*.nvm"))+sorted((ROOT/"tests/edge_cases_v2").glob("*.nvm"))
    digests={b:sha(b.read_bytes()) for b in [FULL,LITE,WORKER,DEV_WORKER]}
    for b in (FULL,LITE):
        check_mcp(b)
        assert invoke(b,"--version")=="neurovm 0.10.1"
    full=bench(FULL)
    lite=bench(LITE)
    commit = os.environ.get("GITHUB_SHA")
    if os.environ.get("GITHUB_ACTIONS") == "true":
        assert commit and commit == invoke("git","rev-parse","HEAD")
    for data in (full, full["jit"], lite):
        assert data["source_commit"] == commit
    assert full["parity_mismatches"]==0
    expected=references()
    facts=verify(FULL,"interpreter",full,files,expected)
    assert verify(FULL,"jit",full["jit"],files,expected)==facts
    assert verify(LITE,"interpreter",lite,files,expected)==facts
    # Keep the original one-pass numbers immutable. Nine more complete
    # passes run in distinct processes and must match the same oracle.
    jit=full["jit"]
    pooled=list(jit["cli_samples"])
    for _ in range(9):
        repeat=jit.copy()
        assert verify(FULL,"jit",repeat,files,expected)==facts
        pooled.extend(repeat["cli_samples"])
    assert len(pooled)==260
    jit["cli_repeated"]={"passes":10,"samples":pooled,
                         **{k:percentiles(pooled,k) for k in
                            ("elapsed_us","wall_us","verify_us","compile_us","exec_us")}}
    print("JIT across 10 fresh-process passes",jit["cli_repeated"]["elapsed_us"])
    samples, control = measurements(jit,files,facts,expected)
    assert all(sha(b.read_bytes())==v for b,v in digests.items())
    ext=".exe" if os.name=="nt" else ""
    data={"neurovm"+ext:FULL.read_bytes(),"interpreter/neurovm"+ext:LITE.read_bytes(),
          "LICENSE":(ROOT/"LICENSE").read_bytes()}
    full["standalone_interpreter"]=lite
    full["sha256"]={name:sha(value) for name,value in data.items() if name!="LICENSE"}
    report=json.dumps(full,indent=2,ensure_ascii=True)+"\n"
    (OUT/"eval_report.json").write_text(report,encoding="utf8")
    data["eval_report.json"]=report.encode()
    data["ipc_samples.json"]=json.dumps(samples,separators=(",",":")).encode()
    if control is not None:
        data["pipe_control.json"]=json.dumps(control,separators=(",",":")).encode()
    data["SHA256SUMS"]="".join(f"{sha(v)}  {k}\n" for k,v in data.items()).encode()
    package=OUT/f"neurovm-v0.10.1-{full['os']}-{full['arch']}.zip"
    with zipfile.ZipFile(package,"w") as z:
        for name,value in data.items():
            item=zipfile.ZipInfo(name)
            item.create_system=3
            item.external_attr=(0o100755 if name in full["sha256"] else 0o100644)<<16
            z.writestr(item,value,compress_type=zipfile.ZIP_DEFLATED)
    with zipfile.ZipFile(package) as z:
        assert z.testzip() is None
        assert all(z.read(k)==v for k,v in data.items())
    checksum=f"{sha(package.read_bytes())}  {package.name}\n"
    (OUT/"SHA256SUMS").write_text(checksum)
    print(checksum,full["sha256"])


if __name__=="__main__":
    main()
