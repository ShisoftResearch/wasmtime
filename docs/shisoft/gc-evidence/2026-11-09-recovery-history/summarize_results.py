from pathlib import Path
import json,collections
out=Path(__file__).parent
for label in ['exclusive-default-sampled','exclusive-mvcc-sampled','interleaved-mvcc-sampled']:
 p=out/(label+'-audit.json')
 if not p.exists():continue
 a=json.loads(p.read_text());print(label,a['record_counts'])
 for arm in a['arms']:
  m=arm['measurements'];h=m['sampled_peak_exact_history'];r=m['recovery_read_sums']['cold_open'];f=arm['final_physical']
  print(arm['case'],arm['arm'],'history bytes',h['total']['record_bytes'],'selected',h['selected_closure']['record_bytes'],'historical',h['other_published_manifests']['record_bytes']+h['other_published_dependencies']['record_bytes'],'unref',h['unreferenced_images']['record_bytes'],'reads',r['gc_record_reads'],'repeat',r['repeated_gc_record_reads'],'readbytes',r['gc_record_bytes'],'repeatbytes',r['repeated_gc_record_bytes'],'reusedkeys',arm['generation_reuse']['distinct_reused_block_keys'],'finalpgc',f['pgc_log_entries'],f['pgc_data_extent_tail_bytes'])
