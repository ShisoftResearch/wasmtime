import hashlib,json,sys
from pathlib import Path

def audit(path):
    raw=path.read_bytes();rows=[json.loads(s) for s in raw.splitlines()]
    run=rows[0];assert run['record']=='run' and run['format']=='retained-view-usage-v1'
    cases=[(n,n) for n in run['populations']]+[(128,run['large_array_length'])]
    assert len(rows)==2*len(cases)+3 and rows[-1]=={'record':'complete','passed':True}
    assert rows[-2]['record']=='allocation_run' and rows[-2]['valid'] is True
    cells=[]
    for i,(n,length) in enumerate(cases):
        a,b=rows[1+i*2:3+i*2]
        assert (a['record'],b['record'])==('standalone_e','interleaved_cycle')
        assert (a['objects'],a['array_length'],b['objects'],b['array_length'])==(n,length,n,length)
        for key in ['fresh','pending','prepared']:
            assert a[key]['inventory_entries']==a[key]['version_entries']==n
        assert a['fresh']['prepared_entries']==0 and a['pending']['preparing_entries']==1
        assert a['prepared']['prepared_entries']==n and a['prepared']['preparing_entries']==0
        assert a['prepared']['inline_bytes_lower_bound']>=a['fresh']['inline_bytes_lower_bound']>0
        assert a['physical_before']['totals']==a['physical_after']['totals']
        assert b['inventory_e']==b['inventory_next_cycle']==n and b['inventory_f']==n+1
        assert 0<b['application_commits']<=4 and b['source_preparation_bytes']>0
        assert b['closing_inventory_entries_max']==b['closing_keep_entries_max']==n+1
        assert b['combined_e_closing_inline_lower_bound_sampled_max']>=b['closing_inline_bytes_lower_bound_max']>0
        assert b['exclusive_after_open_ns_sum']>=b['exclusive_after_open_ns_max']>0
        assert b['gc_call_ns_sum']==b['initial_closed_call_ns_sum']+b['open_return_call_ns_sum']+b['exclusive_after_open_ns_sum']
        allocation=None
        if run['allocation_profile']['enabled']:
            def gc(key):
                snap=a[key];assert snap['valid'] is True
                snap=snap['snapshot'];return snap['origins'][snap['phase_order'].index('gc')]['requested']['current']
            base=gc('allocation_before')
            allocation={k:gc(k)-base for k in ['allocation_captured','allocation_prepared','allocation_dropped']}
            assert allocation['allocation_dropped']==0 and allocation['allocation_captured']>0
            assert allocation['allocation_prepared']>=allocation['allocation_captured']
        cells.append({'objects':n,'array_length':length,'fresh_e_inline_bytes_lower_bound':a['fresh']['inline_bytes_lower_bound'],
          'prepared_e_inline_bytes_lower_bound':a['prepared']['inline_bytes_lower_bound'],'gc_origin_requested_current_deltas':allocation,
          'closing_inline_bytes_lower_bound_sampled_max':b['closing_inline_bytes_lower_bound_max'],
          'combined_e_closing_inline_bytes_lower_bound_sampled_max':b['combined_e_closing_inline_lower_bound_sampled_max'],
          'gc_call_ns_sum':b['gc_call_ns_sum'],'exclusive_after_open_ns_sum':b['exclusive_after_open_ns_sum'],
          'exclusive_after_open_ns_max':b['exclusive_after_open_ns_max'],
          'occupied_payload_blocks_before':b['physical_before']['totals']['occupied_payload_blocks'],
          'occupied_payload_blocks_peak_sampled':b['physical_sampled_peak']['maxima']['physical.occupied_payload_blocks'],
          'occupied_payload_blocks_complete':b['physical_complete']['totals']['occupied_payload_blocks'],
          'occupied_payload_blocks_next_cycle':b['physical_next_cycle']['totals']['occupied_payload_blocks']})
    small=[c for c in cells if c['objects']==128 and c['array_length']==128]
    if small:
        big=cells[-1]
        assert small[0]['fresh_e_inline_bytes_lower_bound']==big['fresh_e_inline_bytes_lower_bound']
        assert small[0]['prepared_e_inline_bytes_lower_bound']==big['prepared_e_inline_bytes_lower_bound']
    return {'passed':True,'ledger':str(path),'ledger_sha256':hashlib.sha256(raw).hexdigest(),'rows':len(rows),
      'profiled':run['allocation_profile']['enabled'],'filesystem':run['filesystem'],'cells':cells,
      'scope':'finite fixture and counter checks; inline lower bounds exclude tree/mapping/other-owner costs; GC-origin requested delta is scoped allocation-origin accounting, not physical RAM; exclusive-after-open includes F plus cleanup; occupancy sampled; no device/power-loss/hard-bound proof'}

if __name__=='__main__':
    result=audit(Path(sys.argv[1]));Path(sys.argv[2]).write_text(json.dumps(result,indent=2)+'\n');print('PASS',result['rows'],'rows',len(result['cells']),'cells','profiled',result['profiled'])
