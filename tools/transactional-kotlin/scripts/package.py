#!/usr/bin/env python3
import argparse
import gzip
import io
import pathlib
import tarfile


def create_archive(root, destination):
    destination.parent.mkdir(parents=True, exist_ok=True)
    excluded = {"target", "dist", "build", ".gradle", ".kotlin", "__pycache__", ".git"}
    with destination.open("wb") as raw:
        with gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as compressed:
            with tarfile.open(fileobj=compressed, mode="w") as archive:
                for source in sorted(root.rglob("*")):
                    relative = source.relative_to(root)
                    if excluded.intersection(relative.parts) or source == destination:
                        continue
                    if not source.is_file() or source.is_symlink():
                        continue
                    entry = archive.gettarinfo(str(source), arcname=str(pathlib.Path("transactional-kotlin") / relative))
                    entry.uid = entry.gid = entry.mtime = 0
                    entry.uname = entry.gname = ""
                    entry.mode = 0o755 if source.name == "gradlew" else 0o644
                    payload = source.read_bytes()
                    if relative == pathlib.Path("Cargo.lock"):
                        payload = payload.split(b"\n[[patch.unused]]", 1)[0].rstrip() + b"\n"
                    entry.size = len(payload)
                    archive.addfile(entry, io.BytesIO(payload))


def main():
    parser = argparse.ArgumentParser(description="Create a standalone transactional Kotlin source archive")
    parser.add_argument("--output", type=pathlib.Path, required=True)
    arguments = parser.parse_args()
    root = pathlib.Path(__file__).resolve().parents[1]
    destination = arguments.output.resolve()
    create_archive(root, destination)
    print(destination)


if __name__ == "__main__":
    main()
