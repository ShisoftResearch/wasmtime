from pathlib import Path
import re
import subprocess

cache = Path(__file__).parent
def suite_count(label):
    text = (cache / (label + '.log')).read_text()
    match = re.search(r'test result: ok\. (\d+) passed; 0 failed;', text)
    assert match, label
    return f'{int(match.group(1)):,}'
default_count = suite_count('full-default-final')
mvcc_count = suite_count('full-mvcc-final')

root = Path('/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/gc-interleaving')
main = Path('/home/shisoft/Dropbox/Code/Research/wasmtime')
report = root / 'docs/shisoft/2026-11-09-gc-autopilot-completion-results.md'
assert report.is_file() and '{{' not in report.read_text()
assert (root / 'docs/shisoft/gc-evidence/2026-11-09-autopilot-completion/index.json').is_file()
p = root / 'docs/shisoft/2026-11-02-persistent-gc-next-phase-plan.md'
s = p.read_text()
old = 'and model-checked; retained-view recovery and opt-in MVCC interleaving implemented,\nwith integrated runtime qualification recorded below.'
assert old in s
s = s.replace(old, 'and model-checked; all six delivery stages and required meeting follow-up are\nimplemented, documented and qualified for the supported one-Store mode below.')
anchor = '## Autopilot completion batch — November 9\n'
assert s.count(anchor) == 1
s = s.replace(anchor, f'''The [autopilot completion report](2026-11-09-gc-autopilot-completion-results.md)
closes the remaining qualification and documentation batch. Default/MVCC suites
pass {default_count}/{mvcc_count} tests; late array recovery reaches 94.06% of its fixed-view trace;
four exclusive-phase process cuts, scoped native/repeated-work and failed-image
accounting, native protection/actual-retirement observations and larger normal-
budget release runs pass. The [Eliot document](persistent-gc-design-for-eliot.md)
now connects the algorithm, types, layouts, publication and recovery rules.
The report and portable archive distinguish exact scoped measurements from
sampled peaks, conservative unknown causes and unmeasured global quantities.
No new mid-cycle retirement protocol, persistent address directory or memory
bound was added. Optional locality experiments and unsupported parallel modes
remain future extensions, not unfinished required delivery items.

''' + anchor)
start = s.index(anchor)
end = s.index('## Meeting work checklist', start)
section = s[start:end]
assert section.count('- [ ]') == 7
s = s[:start] + section.replace('- [ ]', '- [x]') + s[end:]
s = s.replace('Current priority (November 9 autopilot): finish the remaining qualification,\naccounting and Eliot-facing documentation.',
              'Current status (November 9 autopilot): required qualification, scoped\naccounting and Eliot-facing documentation are complete.')
old = '- [ ] Add late-cycle interruption/recovery measurements, extend scale/workloads as needed and measure complete object-body/control/reader protection accounting, exact obsolete/reclaimable or failed-attempt bytes, total native/application replay and discarded graph-trace work. Current counters are narrower; hard resource/pause bounds are not this phase\'s completion criterion.'
assert old in s
s = s.replace(old, '- [x] Qualify late marking and finalization/relocation/retirement recovery; measure labeled native replay visits, accepted/discarded logical trace work, native payload/protection partitions, confirmed physical retirement and isolated failed-attempt PGC image bytes; run larger normal-budget release workloads. Preserve unknown protection causes and unmeasured global totals explicitly; no hard resource/pause guarantee is claimed.')
s = s.replace('- [ ] Finish the Eliot-facing design and type/log/recovery documentation after the protocol stabilizes.',
              '- [x] Finish the Eliot-facing algorithm, identity/lifetime, type/layout, publication/log, recovery and scheduling explanation with safety/progress arguments and source-bound evidence.')
rows = {
    '| Explain the algorithm, abstractions and data structures;': '| Explain the algorithm, abstractions and data structures; 1:15:46–1:24:49 | Complete implemented design and source mapping | [Eliot document](persistent-gc-design-for-eliot.md): E/F/C, RAM/durable state, pseudocode, rationale and separate safety, termination and eventual-reclamation arguments. |',
    '| Distinguish object contents, publication records, RAM tables and recovery;': '| Distinguish object contents, publication records, RAM tables and recovery; 27:32–33:44 | Implemented and documented | The Eliot document explains normal commit, abort, relocation lineage, complete publication evidence and scan reconstruction of current and E versions. |',
    '| Measure long-cycle retained history;': '| Measure long-cycle retained history; 38:14–40:29 | Required finite qualification complete | [Completion report](2026-11-09-gc-autopilot-completion-results.md): late repeated exits, larger release workloads, retained PGC/protection classes, labeled native replay, discarded logical work, exact isolated-attempt images, confirmed retirement and reuse. Unknown causes remain explicit; no mid-mark trimming was justified by these finite runs. |',
    '| Explain persistent types/layouts and module binding;': '| Explain persistent types/layouts and module binding; 1:09:26–1:14:34 | Existing implementation and detailed design complete | Eliot document maps object/array headers, durable layout IDs and trace slots, module manifest/namespace checks and runtime rebinding to the source and existing full-suite coverage. |',
}
for prefix, row in rows.items():
    matches = [line for line in s.splitlines() if line.startswith(prefix)]
    assert len(matches) == 1, prefix
    s = s.replace(matches[0], row)
s = s.replace('The tasks below record the completed implementation batch. Host-boundary scheduling is implemented. The current follow-up\nis broader operating-cost/scalability work and eventual design polishing.\nDocument polishing remains deferred by user request. Both physical layouts and\nthe existing exclusive mode are covered by the recorded runtime qualification.',
              'The tasks below record the completed implementation batch. Host-boundary\nscheduling, required operating observations and Eliot-facing documentation are\ncomplete. Both physical layouts and the existing exclusive mode are covered by\nthe recorded runtime qualification. Larger-scale optimization remains optional\nand should start from measurements rather than new speculative machinery.')
anchor = '## Target and limits\n'
assert s.count(anchor) == 1
s = s.replace(anchor, '''The remaining sections preserve the original implementation sequence and its
acceptance criteria. Completed status is recorded in the checklist above; the
current behavior is described in the Eliot document and completion report.

''' + anchor)
p.write_text(s)

# The user's main-checkout plan is an untracked review copy. Preserve every
# tracked main change and make this copy's relative links resolve into the worktree.
before = subprocess.check_output(['git', 'diff', '--name-status'], cwd=main, text=True)
copy = main / p.relative_to(root)
assert subprocess.run(['git', 'ls-files', '--error-unmatch', str(copy.relative_to(main))], cwd=main,
                      stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode != 0
def absolute_link(match):
    target = match.group(1)
    if target.startswith(('/', '#')) or '://' in target:
        return match.group(0)
    path, separator, fragment = target.partition('#')
    resolved = str((p.parent / path).resolve()) + (separator + fragment if separator else '')
    return '](' + resolved + ')'
copy.write_text(re.sub(r'\]\(([^)]+)\)', absolute_link, s))
assert subprocess.check_output(['git', 'diff', '--name-status'], cwd=main, text=True) == before
print('Updated worktree checklist and untracked main review copy; tracked main status unchanged.')
