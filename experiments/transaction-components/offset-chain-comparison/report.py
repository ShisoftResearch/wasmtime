#!/usr/bin/env python3
"""Generate a three-way report and figures only from a verified native campaign."""
import argparse
import json
from pathlib import Path

import analyze

TITLES = {'baseline-offset': 'Baseline offset', 'optimized-offset': 'Optimized offset',
          'object-table': 'Object table'}
COLORS = {'baseline-offset': '#657786', 'optimized-offset': '#007f86', 'object-table': '#b76524'}
VISIBILITY = {'single': 'Single version', 'mvcc': 'MVCC'}


def generate(campaign, output, plots=True):
    analyze.analyze(campaign, output)
    summaries = json.loads((output / 'summary.json').read_text())
    comparisons = json.loads((output / 'pairwise_summary.json').read_text())
    plan = json.loads((campaign / 'plan.json').read_text())
    host = json.loads((campaign / 'host.json').read_text())
    build = json.loads(Path(host['build_path']).read_text())
    rows = {(r['visibility'], r['parents'], r['updates'], r['variant'], r['metric']): r for r in summaries}
    ratios = {(r['visibility'], r['parents'], r['updates'], r['numerator'], r['denominator'], r['metric']): r
              for r in comparisons}
    groups = sorted({(c['visibility'], c['parents'], c['updates']) for c in plan['cases']})
    headlines = []

    def cell(group, variant, metric, scale):
        row = rows.get((*group, variant, metric))
        if row is None or row['observations'] != plan['repetitions']:
            return 'N/A'
        return f'{row["median"] / scale:.3f} [{row["min"] / scale:.3f}, {row["max"] / scale:.3f}]'

    def ratio_cell(group, denominator, metric):
        row = ratios.get((*group, 'optimized-offset', denominator, metric))
        if row is None or not row['complete']:
            return 'N/A'
        return f'{row["paired_ratio_median"]:.3f} [{row["ratio_min"]:.3f}, {row["ratio_max"]:.3f}]'

    def table(title, metric, unit, scale, paired=False, selected_groups=None):
        lines = ['', '## ' + title, '',
            f'Values are medians [minimum, maximum] across {plan["repetitions"]} matched '
            f'trials, in {unit}. N/A means unavailable or incomplete accounting.']
        if paired:
            lines += ['', 'Ratios are medians [minimum, maximum] of matched within-trial '
                'optimized/comparator ratios. Below 1 favors optimized offsets for these '
                'duration metrics. Ratios are not ratios of rounded table medians.']
        headers = ['Visibility', 'Parents', 'Commits'] + [TITLES[v] for v in analyze.VARIANTS]
        if paired:
            headers += ['Optimized / baseline', 'Optimized / table']
        lines += ['', '| ' + ' | '.join(headers) + ' |',
                  '|' + '|'.join(['---'] + ['---:'] * (len(headers) - 1)) + '|']
        for group in groups if selected_groups is None else selected_groups:
            divisor = scale(group)
            values = [cell(group, v, metric, divisor) if divisor > 0 else 'N/A' for v in analyze.VARIANTS]
            columns = [VISIBILITY[group[0]], str(group[1]), str(group[2]), *values]
            if paired:
                columns += [ratio_cell(group, v, metric) for v in ('baseline-offset', 'object-table')]
            lines.append('| ' + ' | '.join(columns) + ' |')
            headlines.append(dict(visibility=group[0], parents=group[1], updates=group[2], metric=metric,
                unit=unit, divisor=divisor,
                variants={v: rows.get((*group, v, metric)) for v in analyze.VARIANTS},
                paired_comparisons=[ratios.get((*group, a, b, metric)) for a, b in analyze.COMPARISONS]))
        return lines

    capacity_mib = plan['log_blocks'] / 2
    lines = ['# Table and offset transaction comparison', '',
        'Measured whole-runtime profiles using the same native harness, guest program and '
        'correctness protocol. This report compares the baseline offset runtime, optimized offsets, '
        'and object-table addressing. Timing ratios describe these complete runtime '
        'profiles; profiling is needed to apportion their costs.', '',
        f'Campaign scope label: `{plan["scope"]}`. Host: `{host["platform"]}`. '
        'File-backed storage results do not establish Optane/PMEM behavior or physical device traffic.', '',
        '| Variant | Runtime source | Addressing |', '|---|---|---|']
    for variant in analyze.VARIANTS:
        source = build['sources']['reference' if variant == 'baseline-offset' else 'candidate']
        lines.append(f'| {TITLES[variant]} | `{source["revision"]}` | '
                     f'{"ObjectTable" if variant == "object-table" else "PersistentOffset"} |')
    lines += ['', f'Verified {len(plan["cases"])} native processes, with {plan["repetitions"]} '
        f'matched repetitions per visibility/workload and all three variants. Initial log '
        f'capacity is {plan["log_blocks"]} blocks of 512 KiB ({capacity_mib:g} MiB) for every '
        'variant. Automatic GC is disabled on every Store. Full graph validation, host-alias '
        'checks, repeated-read checksums and completed-GC checks must pass before inclusion.', '',
        'The tables retain across-trial min/max spreads. These are observed ranges, not '
        'confidence intervals or latency-tail estimates. All pairwise comparisons, including '
        'baseline/table, are available in the machine-readable summaries.']
    zero_groups = [g for g in groups if g[2] == 0]
    if zero_groups:
        lines += table('Zero-history current-version direct reads',
                       'reads.zero_history_repeat_child.duration_ns',
                       'microseconds per fixed-field loop iteration',
                       lambda g: plan['repeat_reads'] * 1e3, True, zero_groups)
        lines += ['', 'These cases seed the same graph at value 7 and perform zero update '
            'calls. The child has one published version; the metric reuses the existing '
            'timed direct-child repeat call, without extracting or forcing a latest physical '
            'pointer. It includes pglobal access, casts, a fixed field read, loop/checksum '
            'work and one transaction boundary. Warmup and the initial oracle have already '
            'touched the graph. This is a warm seeded-version control, not a cold read or '
            'an assertion that post-update roots contain the newest physical offset.']
    lines += table('Scalar repeats after one capability cast',
                   'reads.repeat_in_one_transaction.child_precast.duration_ns',
                   'microseconds per fixed-field loop iteration',
                   lambda g: plan['repeat_reads'] * 1e3, True)
    lines += ['', 'The repeat_child_precast export obtains a read-capability local with one '
        'pglobal lookup and tref.cast_read before the loop. Each iteration reads the same '
        'scalar field and contributes to the checked checksum. The single cast, transaction '
        'boundary and loop arithmetic remain in the batch duration; casts and root lookup '
        'are absent from the per-iteration body. This sample runs after the original alias '
        'and child repeats, so it describes a hot scalar path. Only zero-update rows are '
        'seeded single-version controls; nonzero histories can still start from an old '
        'physical word. The existing alias metrics retain their original ordering.']
    lines += table('Committed updates', 'writes.native_calls.total_ns', 'ms per committed update',
                   lambda g: g[2] * 1e6, True)
    lines += ['', 'Each update is one native guest transaction through commit/return. '
        'The displayed value divides summed native-call time by the exact commit count; '
        'sample recording and checksum guards are outside those call clocks. Zero-update '
        'rows have no timed commits: per-update durations/accounting and their ratios are N/A. '
        'Creation and the seed transaction still perform setup writes outside this window.']
    lines += table('Repeated alias reads after updates',
                   'reads.repeat_in_one_transaction.alias.duration_ns',
                   'microseconds per loop iteration', lambda g: plan['repeat_reads'] * 1e3, True)
    lines += ['', f'Each batch has {plan["repeat_reads"]} iterations in one current-snapshot '
        'transaction. This amortizes host entry/commit overhead, while retaining the guest '
        'loop, indexing, casts, resolution and checksum work. It is not isolated scalar-load '
        'latency. Read-triggered forwarding-cache work remains inside native call timing. '
        'Committed-update count is not measured physical chain length.']
    lines += table('First persistent alias read after updates', 'reads.first_alias.duration_ns',
                   'microseconds per native transaction', lambda g: 1e3, True)
    lines += ['', 'This persistent array → parent → child read precedes the old host-alias '
        'read, separate-transaction loops, repeat batches and the post-update full oracle. '
        'The later host-alias observation is ordered after it and is not independently cold.']
    if plots:
        lines += ['', '![Absolute update and repeated-alias costs by variant](comparison.png)', '',
                  'Bars show trial medians; error bars show across-trial min/max. '
                  'Update panels start at zero; read panels use a logarithmic scale.']
    lines += table('Warm OS cache Store reopening before GC',
                   'setup.pre_gc_reopen.store_open_total_ns', 'ms per reopen', lambda g: 1e6, True)
    lines += table('Repeated alias reads after reopening',
                   'reopened_reads.repeat_in_one_transaction.alias.duration_ns',
                   'microseconds per loop iteration', lambda g: plan['repeat_reads'] * 1e3, True)
    lines += table('Quiescent RetainedGraph collection to completion',
                   'gc.native_calls.wall_loop_ns', 'ms per completed collection', lambda g: 1e6, True)
    lines += ['', 'Reopening reuses the compiled Engine/Module and creates a fresh Store, '
        'reapplies configuration and instantiates the same module. It is not process startup '
        'or an OS/device-cache eviction. GC follows reopening, reads and validation, with '
        'host aliases released. Its wall loop includes API calls and driver counter recording; '
        'neither GC nor reopening contributes to write/read call clocks.']
    lines += table('Linux write accounting during updates', 'writes.proc_self_io_delta.write_bytes',
                   'KiB per committed update', lambda g: g[2] * 1024)
    lines += table('Linux write accounting during post-update reads', 'reads.proc_self_io_delta.write_bytes',
                   'KiB per complete read phase', lambda g: 1024)
    lines += table('Linux write accounting during reopened reads', 'reopened_reads.proc_self_io_delta.write_bytes',
                   'KiB per complete reopened read phase', lambda g: 1024)
    lines += ['', 'These are optional `/proc/self/io` process counters sampled outside '
        'call clocks. Read phases include first/host-alias checks, separate transactions, '
        'repeat batches, rooting conversions and checksum guards. Unflushed mapped cache '
        'stores can produce zero deltas. Zero accounting does not mean no cache writes or '
        'no PMEM traffic. Delayed writeback and process attribution prevent interpreting '
        'these values as physical traffic, flush counts or object-record bytes. `wchar`, '
        '`syscw` and cancelled-write deltas are also retained in the CSVs. Logical file '
        'length includes capacity and is reported separately from accounting.']
    for stage, title in [('before_updates', 'Resident memory before updates'),
                         ('after_updates', 'Resident memory after updates'),
                         ('after_pre_gc_reopen', 'Resident memory immediately after reopening')]:
        for field in ('VmRSS', 'RssAnon', 'RssFile'):
            lines += table(title + ': ' + field, f'memory.snapshots.{stage}.{field}',
                           'MiB of process-wide resident accounting', lambda g: 1024 * 1024)
    lines += ['', 'RSS snapshots are optional, approximate `/proc/self/status` accounting '
        'converted to bytes, outside timed windows and before reopened guest reads/oracles. '
        'They include engine/code, mappings, allocator state and harness allocations; they '
        'do not isolate object payload RAM or exact heap size.', '', '## Verification and scope', '',
        f'- Plan order: `{plan["order"]}`. CPU pin: {plan["cpu"]}. The controller does not '
        'reserve an exclusive core or stop unrelated jobs. Host and per-case load snapshots '
        'remain in the raw evidence; paired ranges do not remove all machine noise.',
        f'- Per read phase: {plan["reads"]} separate alias transactions and '
        f'{plan["reads"]} separate direct-child transactions, plus first-alias/host checks '
        f'where applicable and {plan["repeat_reads"]} repeat iterations per path.',
        '- An additional fixed-field repeat batch casts once before its loop. Its checksum '
        'is verified in the initial Store and after reopening; the full graph oracle is unchanged.',
        f'- Distinct parents share one child; padding fields per parent: {plan["padding_fields"]}. '
        'The child starts at 7 and ends at 7 plus the exact committed-update count, including zero. '
        'The complete graph and aliases are checked after writes, reopening, GC, and reopening GC results.',
        '- Both visibility profiles read current committed state. There is no pinned old '
        'MVCC snapshot across updates, concurrent writer, moving-GC experiment or power-failure test.',
        '- Compilation, instantiation, seeding, initial read warmup and full graph oracles '
        'are outside native call timing. Commit and any read-triggered maintenance within '
        'the guest/runtime call remain timed.',
        '- Source facts or a source diagram do not by themselves apportion measured costs. '
        'No traversal counts or profile-based causal attribution are inferred from timing ratios.',
        '- Analysis rechecks the exact campaign validator, archived runner, build manifest, '
        'binaries, plan, every stdout/stderr and validation receipt, then reruns native contracts. '
        'Missing variants, duplicate trials, altered checksums or incomplete campaigns are rejected.', '',
        '## Reproduction and evidence', '', f'Campaign: `{campaign}`.', '',
        '- [Variant summaries](summary.csv) and [pairwise summaries](pairwise_summary.csv).',
        '- [Individual numeric observations](observations.csv) and [matched ratios](pairs.csv).',
        '- [Source, binary, raw-input and analyzer bindings](inputs.json).',
        '- `compare.py build` / `compare.py run` own source preparation and native execution; '
        '`analyze.py` owns independent revalidation and tabulation. This generator adds presentation only.', '']
    (output / 'REPORT.md').write_text('\n'.join(lines))
    (output / 'headline.json').write_text(json.dumps(headlines, indent=2, allow_nan=False) + '\n')
    if plots:
        plot(output, rows, groups, plan)
    (output / 'report-inputs.json').write_text(json.dumps(dict(
        report_generator_sha256=analyze.sha(Path(__file__)), plots=plots,
        analysis_inputs_sha256=analyze.sha(output / 'inputs.json'),
        generated_sha256={p.name: analyze.sha(p) for p in sorted(output.iterdir())
                          if p.name in ('REPORT.md', 'headline.json', 'comparison.png', 'comparison.svg')}),
        indent=2) + '\n')
    print('Report: ' + str(output / 'REPORT.md'))


def plot(output, rows, groups, plan):
    import matplotlib
    matplotlib.use('Agg')
    matplotlib.rcParams['svg.hashsalt'] = 'offset-chain-three-way-v1'
    import matplotlib.pyplot as plt
    profiles = sorted({g[0] for g in groups})
    fig, axes = plt.subplots(len(profiles), 2, figsize=(13, 3.8 * len(profiles)),
                             squeeze=False, constrained_layout=True)
    metrics = [('writes.native_calls.total_ns', 'Committed update', 'ms per update'),
               ('reads.repeat_in_one_transaction.alias.duration_ns', 'Repeated alias read', 'µs per iteration')]
    for row_index, profile in enumerate(profiles):
        workloads = [g for g in groups if g[0] == profile]
        for col, (metric, caption, unit) in enumerate(metrics):
            ax = axes[row_index, col]
            positive = True
            plotted = False
            for index, variant in enumerate(analyze.VARIANTS):
                xs, medians, low, high = [], [], [], []
                for i, group in enumerate(workloads):
                    r = rows.get((*group, variant, metric))
                    scale = group[2] * 1e6 if col == 0 else plan['repeat_reads'] * 1e3
                    if r is None or r['observations'] != plan['repetitions'] or scale <= 0:
                        continue
                    xs.append(i + (index - 1) * .25)
                    medians.append(r['median'] / scale)
                    low.append((r['median'] - r['min']) / scale)
                    high.append((r['max'] - r['median']) / scale)
                    positive = positive and r['min'] > 0
                if xs:
                    plotted = True
                    ax.bar(xs, medians, width=.23, label=TITLES[variant], color=COLORS[variant])
                    ax.errorbar(xs, medians, yerr=[low, high], fmt='none', ecolor='#333333', capsize=2)
            if plotted and positive and col == 1:
                ax.set_yscale('log')
            if col == 0:
                ax.set_ylim(bottom=0)
            if not plotted:
                ax.text(.5, .5, 'No complete eligible samples', transform=ax.transAxes, ha='center')
            if col == 0:
                for i, group in enumerate(workloads):
                    if group[2] == 0:
                        ax.text(i, .03, 'N/A', transform=ax.get_xaxis_transform(), ha='center', fontsize=8)
            ax.set_xticks(range(len(workloads)), [f'{g[1]}\n{g[2]}' for g in workloads])
            ax.set_xlabel('Parents / committed updates')
            ax.set_title(VISIBILITY[profile] + ': ' + caption)
            ax.set_ylabel(unit + '; median and min/max')
            ax.grid(axis='y', alpha=.2)
    handles, labels = axes[0, 0].get_legend_handles_labels()
    if handles:
        fig.legend(handles, labels, loc='outside lower center', ncols=3,
                   frameon=False, fontsize=10)
    fig.suptitle(f'Three-way native transaction comparison — {plan["repetitions"]} matched trials\n'
                 f'Campaign scope: {plan["scope"]}', fontsize=13)
    fig.savefig(output / 'comparison.png', dpi=180)
    svg = output / 'comparison.svg'
    fig.savefig(svg, metadata={'Date': None})
    svg.write_text('\n'.join(line.rstrip() for line in svg.read_text().splitlines()) + '\n')
    plt.close(fig)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--campaign', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--no-plots', action='store_true', help='generate verified tables without Matplotlib')
    args = parser.parse_args()
    generate(args.campaign.resolve(), args.output.resolve(), plots=not args.no_plots)
