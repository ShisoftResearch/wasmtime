from pathlib import Path
import json,re
out=Path(__file__).parent
root=Path('/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/gc-interleaving')
labels=[('Default / exclusive','exclusive-default-sampled'),('MVCC / exclusive','exclusive-mvcc-sampled'),('MVCC / interleaved','interleaved-mvcc-sampled')]
audits=[(name,label,json.loads((out/(label+'-audit.json')).read_text())) for name,label in labels]
counts={key:sum(a['record_counts'].get(key,0) for _,_,a in audits) for key in ['mark_exit','batch_cut','pending_publication_exit','recovery_interruption','cold_open','final_reopen','application_churn']}
assert counts=={'mark_exit':72,'batch_cut':72,'pending_publication_exit':9,'recovery_interruption':9,'cold_open':288,'final_reopen':72,'application_churn':24},counts
for mode,n,ignored in [('mvcc',2169,18),('default',2019,16)]:
 log=(out/('full-'+mode+'-final.log')).read_text()
 assert re.search(r'test result: ok\. '+str(n)+r' passed; 0 failed; '+str(ignored)+r' ignored;',log)
rows=[]
for name,label,a in audits:
 raw=[json.loads(line) for line in (out/(label+'.jsonl')).read_text().splitlines()]
 for row in raw:
  if row['record']=='final_reopen':
   h=row['snapshot']['history'];assert h['records']['total']['records']==h['records']['total']['record_bytes']==0
   assert h['physical']['extent_tail_bytes']==h['physical']['extent_header_bytes']==28
   assert h['physical']['residual_or_padding_unknown_bytes']==0
 for case in ['chain','shared-cycle','largearray']:
  u=next(x for x in a['arms'] if x['case']==case and x['arm']=='uninterrupted')
  i=next(x for x in a['arms'] if x['case']==case and x['arm']=='interrupted')
  h=i['measurements']['sampled_peak_exact_history'];r=i['measurements']['recovery_read_sums']['cold_open']
  peak=lambda x:x['measurements']['sampled_peak_exact_history']['total']['record_bytes']/2**20
  assert i['final_physical']['pgc_log_entries']==u['final_physical']['pgc_log_entries']==0
  assert i['final_physical']['pgc_data_extent_tail_bytes']==u['final_physical']['pgc_data_extent_tail_bytes']==28
  assert i['generation_reuse']['distinct_reused_block_keys']>0 and u['generation_reuse']['distinct_reused_block_keys']>0
  rows.append(f"| {name} / {case} | {peak(u):.2f} / {peak(i):.2f} | {h['selected_closure']['record_bytes']/1024:.2f} | {h['unreferenced_images']['record_bytes']/1024:.2f} | {r['gc_record_reads']:,} / {r['repeated_gc_record_reads']:,} |")
text=(out/'report-template.md').read_text().replace('{{TABLE}}','\n'.join(rows))
(root/'docs/shisoft/2026-11-09-gc-recovery-history-results.md').write_text(text)
print(counts)
