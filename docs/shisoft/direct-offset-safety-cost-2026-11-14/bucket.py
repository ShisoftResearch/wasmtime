import re,sys
def load(p):
    d={}
    for l in open(p):
        m=re.match(r'\s*([\d.]+)%\s+\[\.\]\s+(.*)',l)
        if m: d[m.group(2).strip()]=d.get(m.group(2).strip(),0)+float(m.group(1))
    return d
O,T=float(sys.argv[3]),float(sys.argv[4])
o=load(sys.argv[1]); t=load(sys.argv[2])
B=[
 ("admission/segment", r"begin_collective|collective_scope|CollectiveBinding|StorageExecutionOwner|direct_mutator_grant|DirectMutatorGrant|bump_direct_mutator|invalidate_direct_mutator|revalidate_collective|admission|set_mutator_enabled|lock_gc_state|begin_user_transaction_region|UserTransactionRegionPermit|invalidate_mutator"),
 ("frame authentication", r"DirectUserReadScope>::resolve|geometry_for|validate_range|block_meta|DirectRef>::decode|check_extent|validate_block|read_certificate|version_metadata|PersistentDirectRef"),
 ("frame memo / receiver cache", r"frame_facts|memoize|cached_frame|cache_frame|insert_frame|cache_selected|memo_frame|DirectReceiverCache|attach_frame|attach_selected|selected_facts|checked_identity|with_frame_memo|FrameMemo"),
 ("chain navigation", r"select_version|successor|forward_cell|tail_with_budget|direct_selection_key"),
 ("borrowed view / payload", r"borrowed|DirectUserRecord>::read|to_object_value|read_exact|read_range|project_object|table_borrowed|record_matches_mapped_source|FileBackedMapping>::len|copy_exact"),
 ("handle <-> identity", r"object_id_for_transaction_ref_handle|transaction_ref_handle|persistent_object_directory_entry|lock_object_directory|refresh_persistent_object|ObjectTable"),
 ("concurrency control", r"LockBased|validate_read|lock_authority|versioned_granule_version|GranuleId|acquire_granule|OptimisticCertification|validate_granule_read|capture_object_read_witness"),
 ("read dispatch", r"try_managed_direct_read|read_table_object_request|transaction_tstruct_get|transaction_tglobal_get|transaction_global"),
 ("allocator", r"^malloc|^cfree|^free|realloc|_int_|memcpy|memmove|0x0000"),
]
acc={}
for name,src in (("o",o),("t",t)):
    for k,v in src.items():
        cat="other (commit, roots, workspace, ...)"
        for b,rx in B:
            if re.search(rx,k): cat=b;break
        acc.setdefault(cat,[0,0])[0 if name=="o" else 1]+=v*(O if name=="o" else T)/100
tot=[0,0]
print(f"{'bucket':38s} {'offset':>8s} {'table':>8s} {'diff':>8s}   ns/transaction (self time)")
for k,(a,b) in sorted(acc.items(),key=lambda x:-(x[1][0]-x[1][1])):
    tot[0]+=a;tot[1]+=b
    print(f"{k:38s} {a:8.0f} {b:8.0f} {a-b:8.0f}")
print(f"{'sum of listed (>=0.05%)':38s} {tot[0]:8.0f} {tot[1]:8.0f} {tot[0]-tot[1]:8.0f}   measured {O:.0f} vs {T:.0f}")
