import hashlib, os, sys
# gcs-verify.py <blobs.txt> <tree>: print files missing or differing from the git blobs
blobs, tree = sys.argv[1], sys.argv[2]
missing = differ = ok = 0
for line in open(blobs):
    sha, path = line.rstrip("\n").split(" ", 1)
    p = os.path.join(tree, path)
    try:
        data = open(p, "rb").read()
    except OSError:
        missing += 1; print("MISSING", path); continue
    h = hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest()
    if h != sha:
        differ += 1; print("DIFFER", path)
    else:
        ok += 1
print(f"ok={ok} missing={missing} differ={differ}", file=sys.stderr)
