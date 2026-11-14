#!/usr/bin/env python3
"""Summarize native fsdax cut traces and verify the authoritative durable word."""
from collections import Counter
import hashlib
import json
from pathlib import Path


def summarize(case,expected):
    case=Path(case)
    counts=Counter(); recovery=Counter(); words=[]; writebacks=[]
    for line in (case/'events.jsonl').open():
        e=json.loads(line); op=e['operation']; counts[op]+=1
        if e['epoch']>0: recovery[op]+=1
        if op=='store-unit' and e.get('data')=='2222222222222222' and e['epoch']==0: words.append(e)
        if op=='writeback': writebacks.append(e)
    if len(words)!=1: raise RuntimeError('expected one workload word store, got '+str(len(words)))
    offset=words[0]['offset']
    with (case/'durable').open('rb') as f:
        f.seek(offset); word='0x'+format(int.from_bytes(f.read(8),'little'),'016x')
    if word!=expected: raise RuntimeError('durable word mismatch '+word)
    if recovery['store'] or recovery['store-unit'] or recovery['writeback']:
        raise RuntimeError('raw read-only recovery mutated persistent memory')
    with (case/'durable').open('rb') as image:
        digest=hashlib.file_digest(image,'sha256').hexdigest()
    return {'counts':dict(counts),'writeback_count':counts['writeback'],'fence_count':counts['fence'],
            'persisted_eight_byte_units':counts['persist-unit'],'durable_word_offset':offset,
            'durable_word':word,'expected':expected,'workload_store_event':words[0],
            'writebacks':writebacks,'recovery_counts':dict(recovery),
            'recovery_writes':0,'recovery_mount':'ro,noload,dax=always',
            'durable_sha256':digest}


def enrich(root):
    root=Path(root); p=root/'report.json'; report=json.loads(p.read_text())
    for name,expected in [('dirty','0x1111111111111111'),('fenced','0x2222222222222222')]:
        if name in report['cases']:
            report['cases'][name]['service_evidence']=summarize(root/name,expected)
    p.write_text(json.dumps(report,indent=2)); return report


if __name__=='__main__':
    import argparse
    p=argparse.ArgumentParser(description=__doc__); p.add_argument('run')
    print(json.dumps(enrich(p.parse_args().run),indent=2))
