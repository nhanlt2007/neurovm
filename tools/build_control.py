"""Build two pinned workers and retain their respective client sources for paired runs."""
from pathlib import Path
import os
import shutil
import subprocess
import tempfile

BASE = "1100a2ea80770126f421ce5793d0915dcbcf481b"
PREVIOUS = "6873db7ca4601990a12a3d2a736d15b44c1016c6"
ROOT = Path(__file__).resolve().parents[1]
CONTROL = ROOT / "target" / "control"
WORKER = CONTROL / ("neurovm.exe" if os.name == "nt" else "neurovm")


DEV_DIR = CONTROL / "previous"
DEV_WORKER = DEV_DIR / WORKER.name


def build(commit, directory, binary):
    directory.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=CONTROL) as tmp:
        src = Path(tmp)
        # Export only tracked blobs from this exact commit, without executing hooks.
        subprocess.run(["git","archive","--format=zip","-o",str(src/"base.zip"),commit],
                       cwd=ROOT,check=True)
        shutil.unpack_archive(src/"base.zip",src)
        env = dict(os.environ, GITHUB_SHA=commit)
        # Use an isolated build directory so the comparison never replaces the
        # current release worker, even if the comparison build is interrupted.
        build_dir = CONTROL/"build"
        subprocess.run(["cargo","build","--release","--frozen","--target-dir",str(build_dir)],
                       env=env,cwd=src,check=True)
        shutil.copyfile(build_dir/"release"/binary.name,binary)
        binary.chmod(0o755)
        for file in ("examples/bench_ipc.rs","src/transport.rs","src/json.rs"):
            (directory/file).parent.mkdir(exist_ok=True)
            shutil.copyfile(src/file,directory/file)


if __name__ == "__main__":
    build(BASE, CONTROL, WORKER)
    build(PREVIOUS, DEV_DIR, DEV_WORKER)
