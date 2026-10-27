#!/usr/bin/env python3
"""Summarize complete measured ledgers; no benchmark/Cargo execution or extrapolation."""
import argparse
import collections
import hashlib
import importlib.util
import json
from pathlib import Path

CLASSES = ('Unclassified','RecordAppend','LogAppend','Allocator','Visibility','Retirement','Bootstrap')
FIELDS = ('write_attempted_calls','write_attempted_bytes','write_successful_calls','write_successful_bytes')
GC_FIELDS = ('slices','durable_batches','durable_metadata_bytes','copied_bytes','copied_objects','elapsed_ns',
             'control_capture_encoded_bytes','control_capture_encoded_records','control_capture_synchronous_nanos',
             'control_capture_rollback_bytes','control_retired_bytes','reused_copy_certificates','control_forget_batches')

def check(condition, message):
    if not condition:
        raise ValueError(message)

def classes(counters):
    present = {k for k in counters if k.startswith('class_')}
    expected = {f'class_{c}_{f}' for c in CLASSES for f in FIELDS}
    check(present == expected, 'incomplete or unexpected per-class counter set')
    for f in FIELDS:
        check(sum(counters[f'class_{c}_{f}'] for c in CLASSES) == counters[f], 'class partition mismatch: '+f)
    return {'supported': True, 'write_class_count': 7, 'flat_counter_count': 28,
            'classes': {c:{f:counters[f'class_{c}_{f}'] for f in FIELDS} for c in CLASSES}}

def io(counters):
    check(all(type(v) is int and v >= 0 for v in counters.values()), 'invalid I/O counter')
    check(counters.get('mapping_registry_overflow_calls', 0) == 0, 'incomplete mapping observer coverage')
    return {'counters': counters, 'write_classification': classes(counters)}

def snapshots(value):
    if isinstance(value, dict):
        if 'phase_order' in value and 'origins' in value and 'run_id' in value:
            yield value
        else:
            for v in value.values():
                yield from snapshots(v)
    elif isinstance(value, list):
        for v in value:
            yield from snapshots(v)

def summarize(path, validator=Path(__file__).with_name('run.py')):
    raw = path.read_bytes()
    rows = [json.loads(line) for line in raw.splitlines()]
    check(rows and rows[0].get('record') == 'run' and rows[-1].get('record') == 'complete', 'incomplete ledger')
    header, final = rows[0], rows[-1]
    stress = header.get('format') == 'transaction-gc-physical-stress-v1'
    online = header.get('format') == 'transaction-gc-online-v1'
    check(stress or online or header.get('schema') == 5, 'unsupported ledger format')
    validator_status = 'physical/online round coverage and counters checked by this script'
    if not (stress or online):
        spec = importlib.util.spec_from_file_location('measurement_schema_validator', validator)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        module.read_ledger(path, include_scenarios=True)
        validator_status = str(validator)
    profile = final.get('allocation_profile')
    enabled = bool(header.get('allocation_profile', {}).get('enabled'))
    all_snapshots = list(snapshots(rows))
    profile_summary = {'enabled': enabled}
    if enabled:
        check(profile and profile.get('valid') is True, 'missing/INVALID final profile')
        check(all(s['invalid'] == 0 and s['in_flight'] == 0 and not s['unknown_live'] for s in all_snapshots), 'INVALID intermediate profile')
        s = profile['snapshot']
        check(s['active'] is False, 'profile not finished')
        phase_order = s['phase_order']
        check(len(set(x['run_id'] for x in all_snapshots)) == 1, 'multiple profile runs in one ledger')
        profile_summary.update({'valid': True, 'configuration': header['allocation_profile'],
          'instrumentation_storage_bytes': profile['instrumentation_storage_bytes'],
          'requested_hook_lifetime_totals': s['requested'],
          'phase_order': phase_order,
          'by_phase': {phase:{'allocation_origin':s['origins'][i], 'activity':s['activity'][i], 'window':s['windows'][i],
              'sampled_origin_current_max_requested_bytes':max(x['origins'][i]['requested']['current'] for x in all_snapshots)}
              for i,phase in enumerate(phase_order)},
          'frees_by_freeing_phase_and_original_origin':s['frees_by_phase_and_origin'],
          'live_allocations_at_finish':s['live_allocations'], 'usable_enabled':s['usable_enabled'],
          'usable_bytes':s['usable'] if s['usable_enabled'] else None,
          'resident_scopes_entered':s['resident_scopes_entered'], 'profile_snapshot_occurrences':len(all_snapshots)})
    groups = collections.defaultdict(list)
    for r in rows:
        if r['record'] in ('setup','setup_gc','round_gc','steady_initial','measurement','scenario_complete'):
            groups[(r.get('backend',header.get('backend') if online else r.get('case')),r.get('population',r.get('size')))].append(r)
    if online:
        expected_groups = {(header['backend'],n) for n in header['settings']['sizes']}
    elif stress:
        expected_groups = {(b,n) for b in header['backends'] for n in header['settings']['sizes']}
    else:
        expected_groups = {(c,n) for c in header['settings']['cases'] for n in header['settings']['sizes']}
    check(set(groups)==expected_groups, 'missing/extra scenarios')
    scenarios=[]
    for (case,size),rs in sorted(groups.items()):
        setup=[r for r in rs if r['record']==('setup_gc' if online else 'setup')];ms=[r for r in rs if r['record']=='measurement'];end=[r for r in rs if r['record']=='scenario_complete']
        check(len(setup)==1 and len(end)==1,'missing/duplicate scenario boundaries')
        check([r['round'] for r in ms]==list(range(header['settings']['rounds'])),'missing/duplicate/out-of-order rounds')
        validation_summary = None
        round_gc = [r for r in rs if r['record']=='round_gc']
        steady = [r for r in rs if r['record']=='steady_initial']
        if online:
            check(len(steady)==1 and [r['round'] for r in round_gc]==list(range(header['settings']['rounds'])), 'missing online initial/GC rounds')
            check(end[0]['cold_reopens']==1, 'online requires exactly one final cold reopen')
            check(all(r['same_store'] is True and r['same_instance'] is True and r['cold_reopens_so_far']==0 for r in ms), 'online Store/Instance lifetime changed')
        if stress or online:
            observed = []
            validations = []
            for index,r in enumerate(ms):
                if online:
                    validations.extend([round_gc[index]['validation_before_gc'],r['validation_after_gc']])
                else:
                    check(set(r['validation_counts']) == {'before_gc','after_gc','after_reopen'}, 'missing validation phase')
                    validations.extend(r['validation_counts'].values())
            if online:
                validations.extend([steady[0]['validation_counts'],end[0]['validation_after_cold_reopen']])
            for counters in validations:
                check(counters['slots_checked'] == header['array_length'], 'validation did not check every slot')
                check(type(counters['guest_calls']) is int and counters['guest_calls'] > 0, 'invalid recorded guest call count')
                head_keys = [k for k in ('host_checked_slots','guest_group_checked_head_slots','guest_loop_checked_head_slots') if k in counters]
                check(len(head_keys) == 1, 'missing or ambiguous head coverage')
                head = counters[head_keys[0]]
                tail = counters['guest_loop_checked_tail_slots']
                check(type(head) is int and type(tail) is int and min(head,tail)>=0 and head+tail==header['array_length'], 'head/tail coverage mismatch')
                check(0 <= counters['non_null_slots'] <= header['array_length'], 'invalid nonnull coverage')
                observed.append(counters)
            validation_summary = {'checks_per_round':2 if online else 3,'final_cold_reopens':1 if online else len(ms),'slots_per_check':header['array_length'],
                'all_slots_checked':True,'actual_guest_calls_per_check':sorted({x['guest_calls'] for x in observed}),
                'reported_counter_shapes':[dict(x) for i,x in enumerate(observed) if x not in observed[:i]],
                'scope':'recorded actual counters; no equality to historical per-slot or grouped guest-call formulas is assumed'}
        gs=[r['gc'] for r in setup+(round_gc if online else ms)];totals=collections.Counter();gc_io=collections.Counter()
        for g in gs:
            calls=g['calls'];check(calls and calls[-1]['complete'] and not any(c['complete'] for c in calls[:-1]),'bad GC completion')
            for k in GC_FIELDS:
                check(g[k]==sum(c[k] for c in calls),'GC aggregate mismatch: '+k)
                totals[k]+=g[k]
            expected=g['application_io']['counters'];summed=collections.Counter()
            check(not g['application_io']['counter_overflowed'], 'I/O overflow')
            for call in calls:
                observed=call['application_io'];before=observed['before'];after=observed['after'];delta=observed['delta']
                check(set(delta)==set(expected)==set(before['counters'])==set(after['counters']),'different I/O sets')
                check(not before['counter_overflowed'] and not after['counter_overflowed'],'I/O snapshot overflow')
                for k,v in delta.items():
                    check(type(v) is int and v>=0 and v==after['counters'][k]-before['counters'][k], 'bad delta '+k)
                io(delta);summed.update(delta)
            check(dict(summed)==expected,'I/O sum mismatch');gc_io.update(expected)
            totals['api_calls']+=len(calls)
        end=end[0]
        check(end['rounds'] == header['settings']['rounds'], 'scenario round declaration mismatch')
        if stress:
            check(end['qualification'] is (end['rounds'] >= 40), 'incorrect stress qualification flag')
        scenario_io=end['application_io'] if (stress or online) else end['application_io']['counters']
        timing=end.get('scenario_elapsed_ns',end.get('timing',{}).get('elapsed_ns'))
        scenarios.append({'case_or_backend':case,'size_or_population':size,'rounds':len(ms),'stress_qualification':end.get('qualification'),'gc_totals_including_setup':dict(totals),
           'gc_call_io_nested_subset':io(dict(gc_io)), 'whole_scenario_io':io(scenario_io),
           'scenario_elapsed_ns':timing,'online_round_elapsed_ns_total':sum(r['round_elapsed_ns'] for r in ms) if online else None,
           'online_steady_samples':[{'round':r['round'],'delta_from_initial_steady':r['delta_from_initial_steady'],'allocation_profile_after_gc':r['allocation_profile_after_gc']} for r in ms] if online else None,
           'generation_reuse':end.get('generation_reuse'), 'validation':validation_summary,
           'timing_kind':'instrumented allocation-profile run; not baseline latency' if enabled else 'profiling disabled; filesystem/build context still required'})
    return {'ledger':{'path':str(path),'sha256':hashlib.sha256(raw).hexdigest(),'bytes':len(raw),'rows':len(rows)},
      'format':header.get('format',header.get('schema')),'validator':validator_status,'run_metadata':header,
      'compiled_binary_source_binding':None,'filesystem_context':None,'allocation_profile':profile_summary,'scenarios':scenarios,
      'interpretation':{'origin':'Gc-origin retained bytes are NOT pure workspace. Origin records allocation ownership labels; activity records the phase doing each operation.',
       'resident':'partial explicitly tagged owner allocations, including staged clones/failed staging; not solely current installed resident state; moved buffers retain earlier origins.',
       'peak':'requested API hook-lifetime logical overlap envelope, not physical RAM/RSS/mmap/allocator metadata; per-origin peaks need not coincide and must not be summed.',
       'windows':'process-wide live requested bytes/growth while phase active, including overlapping resident/other-origin allocations; not isolated component sizes.',
       'io':'GC-call counters are nested subset of whole scenario; do not add. Class sums partition application writes; no device traffic/power-loss claims.',
       'instrumentation':'fixed recorder storage is separate from tracked allocations; observer JSON/maps/harness and JIT/engine are unscoped application allocations.',
       'provenance':'execution HEAD/environment do not establish compiled-source/binary/command/filesystem provenance; parent supplies those separately.'},
      'unsupported':{'pure_gc_workspace_peak_bytes':None,'component_rss_bytes':None,'physical_owner_heap_peak_bytes':None,'actual_device_bytes':None}}

def main():
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('ledgers',nargs='+',type=Path);p.add_argument('--output',required=True,type=Path);p.add_argument('--schema5-validator',type=Path,default=Path(__file__).with_name('run.py'));a=p.parse_args()
    result={'format':'transaction-gc-profile-workload-summary-v1','runs':[summarize(x,a.schema5_validator) for x in a.ledgers]}
    a.output.write_text(json.dumps(result,indent=2)+'\n');print(a.output)
if __name__=='__main__':main()
