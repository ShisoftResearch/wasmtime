#!/usr/bin/env python3
"""Plan four runtime ABI/visibility checks; --run executes checks, never tests.
Logging/probes stay separate; the existing component runner covers all seven CCs."""
import argparse
import hashlib
import json
from pathlib import Path
import shlex
import subprocess

PROFILES = {
    "default": [],
    "default-mvcc": ["transaction-mvcc"],
    "offset": ["transaction-address-offset"],
    "offset-mvcc": ["transaction-address-offset", "transaction-mvcc"],
}


def source_digest(root):
    names = subprocess.check_output(["git", "ls-files", "-cz", "--others", "--exclude-standard"], cwd=root)
    digest = hashlib.sha256()
    for name in sorted(set(names.decode().split("\0")) - {""}):
        path = root / name
        if path.suffix in (".rs", ".toml", ".lock", ".py"):
            digest.update(name.encode() + b"\0" + path.read_bytes())
    return digest.hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profiles", nargs="+", choices=PROFILES, default=list(PROFILES))
    parser.add_argument("--run", action="store_true", help="otherwise print commands only")
    parser.add_argument("--target-dir", type=Path, required=True)
    parser.add_argument("--output-dir", type=Path)
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    target = args.target_dir.expanduser().resolve()
    out = args.output_dir.expanduser().resolve() if args.output_dir else None
    if target.is_relative_to(root) or (out and out.is_relative_to(root)):
        parser.error("target/output directories must be outside the repository")
    if args.run and (out is None or out.exists()):
        parser.error("--run requires a fresh --output-dir")
    if args.run:
        out.mkdir(parents=True)
    lock = (root / "Cargo.lock").read_bytes()
    report = {"scope": "compile checks only; no behavioral or performance qualification", "profiles": []}
    for name in dict.fromkeys(args.profiles):
        command = ["cargo", "check", "-p", "wasmtime", "--lib", "--offline", "--locked",
                   "-j4", "--target-dir", str(target)]
        if PROFILES[name]:
            command += ["--features", ",".join(PROFILES[name])]
        print(name + ": " + shlex.join(command), flush=True)
        if not args.run:
            continue
        before = source_digest(root)
        with (out / (name + ".log")).open("w") as log:
            result = subprocess.run(command, cwd=root, stdout=log, stderr=subprocess.STDOUT)
        unchanged = before == source_digest(root)
        report["profiles"].append({"name": name, "command": command, "returncode": result.returncode,
                                   "source_sha256": before, "sources_unchanged": unchanged})
        report["lock_unchanged"] = lock == (root / "Cargo.lock").read_bytes()
        (out / "report.json").write_text(json.dumps(report, indent=2) + "\n")
        if result.returncode or not report["lock_unchanged"] or not unchanged:
            return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
