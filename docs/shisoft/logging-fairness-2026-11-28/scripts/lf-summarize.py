#!/usr/bin/env python3
"""lf-summarize.py (from lc27-summarize.py, adds 95% CIs and phase K) <runs-dir> <out-prefix>: summarize the logging cost model runs (COSTJSON lines).

Writes <out-prefix>.json (all aggregates) and <out-prefix>.md (tables):
  timing   phase T: per cell/kind/workers, the per-rep mean commit latency (mean over workers of each worker's
           mean), its median and min..max over reps, plus medians of the per-rep p50 and p99 (worst worker).
  steps    phase P (probe on): per step, ns per commit (sum over workers / commits), median over reps;
           persistence ops per commit (writes, write bytes, atomic words, flush ranges, flush lines, fences).
  counts   phase S (probe on, 1 worker): per-commit totals of persistence ops and events, for K = 1 and 4.
"""
import json, os, re, statistics, sys
from collections import defaultdict

runs, prefix = sys.argv[1], sys.argv[2]
NAME = re.compile(r"^(?P<ph>[STPXK])-(?P<cell>[a-z]+\.[a-z]+\.[a-z]+)-(?P<kind>object|tmemory)-k(?P<k>\d+)-w(?P<w>\d+)-r(?P<r>\d+)\.log$")

def lines(path):
    out = []
    with open(path, errors="replace") as f:
        for line in f:
            at = line.find("COSTJSON ")
            if at >= 0:
                try:
                    out.append(json.loads(line[at + len("COSTJSON "):]))
                except json.JSONDecodeError:
                    pass
    return out

timing = defaultdict(list)       # (cell, kind, k, w) -> [(mean, p50max, p99max)]
steps = defaultdict(lambda: defaultdict(list))   # key -> step -> [per-rep dict]
counts = {}                      # (cell, kind, k) -> dict
events_p = defaultdict(lambda: defaultdict(list))
failures = []
for name in sorted(os.listdir(runs)):
    m = NAME.match(name)
    if not m:
        continue
    d = m.groupdict()
    key = (d["cell"], d["kind"], int(d["k"]), int(d["w"]))
    data = lines(os.path.join(runs, name))
    if len(data) != int(d["w"]):
        failures.append(name)
        continue
    if d["ph"] in "TXK":
        mean = statistics.mean(x["mean_ns"] for x in data)
        timing[(d["ph"],) + key].append((mean, max(x["p50_ns"] for x in data), max(x["p99_ns"] for x in data)))
    if d["ph"] in "PS":
        commits = sum(x["probe"]["commits"] for x in data if x["probe"])
        agg = defaultdict(lambda: defaultdict(int))
        ev = defaultdict(int)
        for x in data:
            for step, s in x["probe"]["steps"].items():
                for f, v in s.items():
                    agg[step][f] += v
            for e, v in x["probe"]["events"].items():
                ev[e] += v
        per = {step: {f: v / max(commits, 1) for f, v in s.items()} for step, s in agg.items()}
        evp = {e: v / max(commits, 1) for e, v in ev.items()}
        mean = statistics.mean(x["mean_ns"] for x in data)
        if d["ph"] == "P":
            for step, s in per.items():
                steps[key][step].append(s)
            steps[key]["(total commit, probe on)"].append({"ns": mean})
            for e, v in evp.items():
                events_p[key][e].append(v)
        else:
            total = defaultdict(float)
            for s in per.values():
                for f, v in s.items():
                    if f != "calls":
                        total[f] += v
            counts[(d["cell"], d["kind"], int(d["k"]))] = {"ops": dict(total), "events": evp, "steps": per, "mean_ns_probe_on": mean}

T975 = {2: 12.706, 3: 4.303, 4: 3.182, 5: 2.776, 6: 2.571, 7: 2.447, 8: 2.365, 9: 2.306, 10: 2.262}

def ci95(xs):
    """Half-width of the 95% t interval of the mean over repetitions."""
    if len(xs) < 2:
        return None
    return T975.get(len(xs), 1.96) * statistics.stdev(xs) / len(xs) ** 0.5

def med(xs):
    return statistics.median(xs) if xs else None

out = {"failures": failures, "timing": [], "steps": [], "counts": []}
for key, reps in sorted(timing.items()):
    ph, cell, kind, k, w = key
    means = [r[0] for r in reps]
    out["timing"].append({"phase": ph, "cell": cell, "kind": kind, "k": k, "workers": w, "reps": len(reps),
                          "median_mean_ns": med(means), "mean_mean_ns": statistics.mean(means), "ci95_ns": ci95(means), "min_mean_ns": min(means), "max_mean_ns": max(means),
                          "median_p50_ns": med([r[1] for r in reps]), "median_p99_ns": med([r[2] for r in reps])})
for key, by_step in sorted(steps.items()):
    cell, kind, k, w = key
    rows = {}
    for step, reps in by_step.items():
        rows[step] = {f: med([r.get(f, 0) for r in reps]) for f in reps[0]}
    out["steps"].append({"cell": cell, "kind": kind, "k": k, "workers": w, "steps": rows,
                         "events": {e: med(v) for e, v in events_p[key].items()}})
for key, c in sorted(counts.items()):
    out["counts"].append({"cell": key[0], "kind": key[1], "k": key[2], **c})
json.dump(out, open(prefix + ".json", "w"), indent=1, sort_keys=True)

md = []
md.append("# Logging cost model runs: summary\n")
if failures:
    md.append("Failed or incomplete runs: " + ", ".join(failures) + "\n")
md.append("## Commit latency, probe off (phase T)\n")
md.append("| phase | cell | kind | K | workers | reps | median of mean (µs) | mean ± 95% CI | min..max | median p50 | median p99 (worst worker) |")
md.append("|---|---|---|---|---|---|---|---|---|---|---|")
for t in out["timing"]:
    if t["phase"] not in "TK":
        continue
    us = lambda v: f"{v/1000:.1f}"
    ci = f"{t['mean_mean_ns']/1000:.2f} ± {t['ci95_ns']/1000:.2f}" if t["ci95_ns"] is not None else "-"
    md.append(f"| {t['phase']} | {t['cell']} | {t['kind']} | {t['k']} | {t['workers']} | {t['reps']} | {us(t['median_mean_ns'])} | {ci} | {us(t['min_mean_ns'])}..{us(t['max_mean_ns'])} | {us(t['median_p50_ns'])} | {us(t['median_p99_ns'])} |")
md.append("\n## Persistence operations per commit, 1 worker (phase S, probe on)\n")
md.append("| cell | kind | K | writes | write B | atomic | flush ranges | flush lines | fences | events per commit |")
md.append("|---|---|---|---|---|---|---|---|---|---|")
for c in out["counts"]:
    o = c["ops"]
    ev = ", ".join(f"{e} {v:.2f}" for e, v in sorted(c["events"].items()))
    md.append(f"| {c['cell']} | {c['kind']} | {c['k']} | {o.get('writes',0):.2f} | {o.get('write_bytes',0):.0f} | {o.get('atomics',0):.2f} | {o.get('flush_ranges',0):.2f} | {o.get('flush_lines',0):.2f} | {o.get('fences',0):.2f} | {ev} |")
md.append("\n## Step breakdown, probe on (phase P, median of 3 reps; ns and ops per commit)\n")
for s in out["steps"]:
    md.append(f"### {s['cell']} {s['kind']} K={s['k']} workers={s['workers']}\n")
    ev = ", ".join(f"{e} {v:.2f}" for e, v in sorted(s["events"].items()))
    md.append(f"Events per commit: {ev or 'none'}\n")
    md.append("| step | ns | writes | flush lines | fences |")
    md.append("|---|---|---|---|---|")
    total = s["steps"].pop("(total commit, probe on)", {}).get("ns")
    for step, r in sorted(s["steps"].items(), key=lambda kv: -(kv[1].get("ns") or 0)):
        md.append(f"| {step} | {r.get('ns',0):.0f} | {r.get('writes',0):.2f} | {r.get('flush_lines',0):.2f} | {r.get('fences',0):.2f} |")
    if total is not None:
        md.append(f"| (whole commit, timed outside) | {total:.0f} | | | |")
    md.append("")
open(prefix + ".md", "w").write("\n".join(md) + "\n")
print(f"{len(out['timing'])} timing keys, {len(out['steps'])} step keys, {len(out['counts'])} count keys, {len(failures)} failures")
