#!/usr/bin/env python3
"""Generate a readable comparison after independent raw-contract verification."""
import argparse
import json
from pathlib import Path
import statistics

import analyze

WORKLOADS = [(1, 1), (1, 64), (128, 1), (128, 64), (1024, 1), (1024, 8)]
PROFILES = [('single', 'Single version'), ('mvcc', 'MVCC enabled')]


def generate(campaign, output):
    analyze.analyze(campaign, output)
    summaries = json.loads((output / 'summary.json').read_text())
    rows = {(r['visibility'], r['parents'], r['updates'], r['metric']): r for r in summaries}
    pairs = []
    import csv
    with (output / 'pairs.csv').open() as stream:
        pairs = list(csv.DictReader(stream))

    def metric(profile, parents, updates, name, scale=1):
        r = rows[(profile, parents, updates, name)]
        return r['old_median'] / scale, r['new_median'] / scale

    def ratios(profile, parents, updates, name, reverse=False):
        result = []
        for r in pairs:
            if (r['visibility'], int(r['parents']), int(r['updates']), r['metric']) == (profile, parents, updates, name):
                a, b = float(r['old']), float(r['new'])
                if reverse:
                    a, b = b, a
                if a > 0 and b > 0:
                    result.append(a / b)
        analyze.require(len(result) == 6, 'six paired positive observations required')
        return statistics.median(result), min(result), max(result)

    lines = ['# Direct offset performance comparison', '',
        'These are measured release-build results on local NVMe with checked file storage. '
        'They compare the complete runtime revisions: eager cascading copies at `19e61eb2c9` '
        'and the forwarding chain at `75394fa3c1`. They are not Optane or native PMem measurements.', '',
        '## Update latency and read cost', '',
        'Each row contains six matched old/new trials. Update latency is the mean native '
        'transaction call time within a trial, followed by the median across trials. The read '
        'column uses repeated parent-alias reads inside one current-snapshot transaction. '
        'It includes the guest loop and transaction boundary. Ratios are medians of paired '
        'ratios, rather than ratios of the displayed rounded medians.', '',
        '| Visibility | Parents | Commits | Old ms/update | Chain ms/update | Update speedup | Old us/alias read | Chain us/alias read | Read slowdown |',
        '|---|---:|---:|---:|---:|---:|---:|---:|---:|']
    result = []
    plan = json.loads((campaign / 'plan.json').read_text())
    for profile, title in PROFILES:
        for parents, updates in WORKLOADS:
            old, new = metric(profile, parents, updates, 'writes.native_calls.total_ns', updates * 1e6)
            rold, rnew = metric(profile, parents, updates,
                                'reads.repeat_in_one_transaction.alias.duration_ns', plan['repeat_reads'] * 1e3)
            write_ratio = ratios(profile, parents, updates, 'writes.native_calls.total_ns')
            read_ratio = ratios(profile, parents, updates, 'reads.repeat_in_one_transaction.alias.duration_ns', True)
            lines.append(f'| {title} | {parents} | {updates} | {old:.3f} | {new:.3f} | {write_ratio[0]:.2f}x | {rold:.2f} | {rnew:.2f} | {read_ratio[0]:.2f}x |')
            result.append(dict(visibility=profile, parents=parents, commits=updates,
                 old_ms_per_update=old, chain_ms_per_update=new,
                 write_speedup=dict(median=write_ratio[0], min=write_ratio[1], max=write_ratio[2]),
                 old_us_per_alias_read=rold, chain_us_per_alias_read=rnew,
                 read_slowdown=dict(median=read_ratio[0], min=read_ratio[1], max=read_ratio[2])))
    large_writes = [r['write_speedup']['median'] for r in result if r['parents'] == 1024 and r['commits'] == 8]
    long_reads = [r['read_slowdown']['median'] for r in result if r['commits'] == 64]
    lines[4:4] = [f'The forward chain makes updates to the shared child '
        f'{min(large_writes):.1f}-{max(large_writes):.1f}x faster in the 1,024-parent/eight-commit '
        f'cases. The cost shifts toward readers: after 64 committed updates, repeated reads '
        f'through unchanged parent references are {min(long_reads):.1f}-{max(long_reads):.1f}x '
        'slower. This is a strong write optimization for these shared graphs, not an '
        'across-the-board speedup.', '']
    lines += ['', 'A greater update speedup favors the chain. A greater read slowdown favors '
              'the old implementation. The scalar read result and every parent/child identity '
              'were checked; a faster incorrect result is rejected.', '',
        '![Update speedup and read slowdown](comparison.png)', '',
        '## Why the costs move between writes and reads', '',
        'The eager implementation republishes persistent objects and roots to rewrite their '
        'stored offsets. The chain publishes changed objects while leaving incoming references '
        'unchanged. This removes cascading publication work from updates.', '',
        'The current chain reader selects a version on each unstaged persistent scalar request. '
        'Selection first follows successors from the supplied offset to the tail, resolving '
        'and validating each successor, and allocates fresh cycle-detection sets. It then '
        'checks visibility and walks backward if necessary. There is no read-resolution '
        'memoization or path compression in this implementation. Even repeated reads inside '
        'one transaction repeat resolution; that transaction amortizes the host boundary, '
        'not the successor walk.', '',
        'These source facts make repeated navigation a concrete optimization target. They '
        'do not apportion the measured cost between traversal, authentication, allocation '
        'and other runtime work: no per-link profiler was collected, and committed-update '
        'count is not a measurement of physical chain length. The comparison covers the '
        'whole revision difference, including its durability and identity machinery.', '',
        'Relevant source: new `transaction/state/direct_chain_read.rs` and '
        '`transaction/persist/direct_address.rs`; old `transaction/state/direct_refs.rs` '
        'and `transaction/persist/direct_graph.rs`, under `crates/wasmtime/src/runtime`.', '',
        '## Reopening and completed GC', '',
        'Reopening uses a fresh Store with an already compiled Engine/Module and warm OS '
        'caches. GC is quiescent, nonmoving RetainedGraph, run to completion after reopening. '
        'Host aliases are released before GC. These columns are separate from update/read timings.', '',
        '| Visibility | Parents | Commits | Old reopen ms | Chain reopen ms | Old completed GC ms | Chain completed GC ms |',
        '|---|---:|---:|---:|---:|---:|---:|']
    for profile, title in PROFILES:
        for parents, updates in WORKLOADS:
            a, b = metric(profile, parents, updates, 'setup.pre_gc_reopen.store_open_total_ns', 1e6)
            c, d = metric(profile, parents, updates, 'gc.native_calls.wall_loop_ns', 1e6)
            lines.append(f'| {title} | {parents} | {updates} | {a:.3f} | {b:.3f} | {c:.3f} | {d:.3f} |')
    lines += ['', '## Storage accounting', '',
        'Both variants use the same 512 chunks of 512 KiB (256 MiB region capacity), with '
        'automatic GC explicitly disabled on every Store. Logical file-length growth is '
        'not write traffic: preallocated capacity hides record activity. Linux process '
        '`write_bytes` deltas below are writeback accounting during the update loop; they '
        'are not application-record bytes, NVMe device traffic, or PMem flush counts.', '',
        '| Visibility | Parents | Commits | Old accounted KiB/update | Chain accounted KiB/update |',
        '|---|---:|---:|---:|---:|']
    for profile, title in PROFILES:
        for parents, updates in WORKLOADS:
            a, b = metric(profile, parents, updates, 'writes.proc_self_io_delta.write_bytes', 1024 * updates)
            lines.append(f'| {title} | {parents} | {updates} | {a:.2f} | {b:.2f} |')
    lines += ['', '## Verification and scope', '',
        '- All 144 measured processes passed their native correctness checks and independent '
        'report validation. Each verified the initialized graph, updates and reads, pre-GC '
        'reopening, completed GC, and post-GC reopening.',
        '- The workload has distinct unchanged parents sharing one child; each update is a '
        'separate committed transaction. One scalar tag per parent proves distinctness. '
        'The initial scalar is 7 and the final scalar is 7 plus the committed-update count.',
        '- Reads include the first persistent-parent path after writes, the pre-update host '
        'alias, 100 separate alias transactions, 100 separate direct transactions, and 2,000 '
        'repeated reads of each path inside a transaction. The first persistent-parent path '
        'runs before other validation; the later host-alias read is not independently cold.',
        '- Both visibility profiles read the latest committed value. They do not benchmark '
        'a pinned old MVCC snapshot, concurrent writers, moving GC, or process/power failure.',
        '- Compilation, instantiation, seeding, warmup, host-handle lookup and graph oracles '
        'are excluded from native call timing. Commit completion and mandatory commit '
        'maintenance remain inside update timing.',
        '- Trials alternate AB/BA order within shuffled configuration rounds. Measurements '
        'are pinned to CPU 14; the machine has unrelated workloads and no exclusive core '
        'reservation. Raw paired spreads are retained; six trials do not establish tails '
        'or production service-level bounds.',
        '- The first attempt used 64 chunks and stopped on an actual contiguous-capacity '
        'error in `mvcc-p1-u64-r1-new`. Its failure and six passing observations are retained '
        'in `measured-v1`; none contributes to this report. Both variants were then given '
        '512 chunks and every measured trial restarted in `measured-v2`.',
        '- No runtime patch, private measurement hook or legacy-format adapter was added. '
        'The same driver, guest fixture and lockfile were compiled against both runtime '
        'trees with the same optimized settings. The source and binary bindings are in '
        'the build receipt; the currently running Optane matrix is a separate experiment.', '',
        '## Reproduction and evidence', '',
        f'Campaign: `{campaign}`. [Verified metric summaries](summary.csv), '
        '[individual paired observations](pairs.csv), and [input bindings](inputs.json). '
        'The source package provides `compare.py build`, `compare.py run`, and this '
        '`report.py` generator. The raw campaign preserves every command, stdout, stderr, '
        'correctness receipt and storage directory.', '']
    (output / 'REPORT.md').write_text('\n'.join(lines))
    (output / 'headline.json').write_text(json.dumps(result, indent=2) + '\n')
    plot(output, result)
    print('Report: ' + str(output / 'REPORT.md'))


def plot(output, results):
    import matplotlib
    matplotlib.use('Agg')
    matplotlib.rcParams['svg.hashsalt'] = 'offset-chain-comparison-v1'
    import matplotlib.pyplot as plt
    from matplotlib.ticker import ScalarFormatter
    fig, axes = plt.subplots(2, 2, figsize=(12, 7), constrained_layout=True)
    labels = [f'{p}\n{u}' for p, u in WORKLOADS]
    for row, (profile, title) in enumerate(PROFILES):
        values = [r for r in results if r['visibility'] == profile]
        for col, key, color, caption in [(0, 'write_speedup', '#1f77b4', 'Update speedup (old / chain)'),
                                         (1, 'read_slowdown', '#c46c1c', 'Read slowdown (chain / old)')]:
            ax = axes[row, col]
            med = [v[key]['median'] for v in values]
            ax.bar(range(6), med, color=color, width=.65)
            ax.errorbar(range(6), med,
                yerr=[[v[key]['median'] - v[key]['min'] for v in values],
                      [v[key]['max'] - v[key]['median'] for v in values]],
                fmt='none', ecolor='#333333', capsize=3, linewidth=1)
            ax.axhline(1, color='#444444', linestyle='--', linewidth=1)
            ax.set_yscale('log')
            ax.yaxis.set_major_formatter(ScalarFormatter())
            ax.set_xticks(range(6), labels)
            ax.set_xlabel('Parents / committed updates')
            ax.set_title(title + ': ' + caption)
            ax.set_ylabel('Ratio; error bars show paired min/max')
            ax.grid(axis='y', alpha=.2)
    fig.suptitle('Direct offsets: write savings and read overhead\nLocal NVMe, six paired trials per workload', fontsize=14)
    fig.savefig(output / 'comparison.png', dpi=180)
    svg = output / 'comparison.svg'
    fig.savefig(svg, metadata={'Date': None})
    svg.write_text('\n'.join(line.rstrip() for line in svg.read_text().splitlines()) + '\n')
    plt.close(fig)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--campaign', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    generate(args.campaign.resolve(), args.output.resolve())
