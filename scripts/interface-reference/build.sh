#!/bin/bash
# Regenerate the Component Interface Reference and Component Implementation Reference pages from a tree's HEAD.
# usage: build.sh <repo-or-worktree> [out-dir]
# Writes <out-dir> (default <tree>/target/interface-reference)/component-interface-reference.html,
# component-implementation-reference.html and src.json (the extracted traits and implementations).
# extract.py reads the code; gen.py writes the page, and gen_graphs.py draws the interface graphs (inline SVG,
# from the code facts in src.json only, never from doc comments). coverage.py then checks that every relation
# in src.json is on the page (a graph edge or box, a trait table, or a figure's build-conditions list) and
# prints its counts. gen_impl.py writes the implementation page from src.json's "impl_types" (impl_types.py) and
# checks that every implementing type, field, blanket impl and Selected* alias has a doc (exit 1 if not); its trait
# links point at the published interface page, IFACE_URL. common.py holds what the two pages share. The output is
# deterministic.
set -e
D=$(cd "$(dirname "$0")" && pwd); R=$(cd "$1" && pwd); O=${2:-$R/target/interface-reference}; mkdir -p "$O"
C=$(git -C "$R" rev-parse --short=10 HEAD)
IFACE_URL=${IFACE_URL:-https://claude.ai/artifact/XtRVg35ZCoSXPL5AdjVMXs}
TRAITS=TransactionComponents,ConcurrencyControl,Visibility,VisibilityState,ReadBackoff,CommitDriver,LoggingScheme,MvccLoggingScheme,CommitSequence,MvccCommitSequence,VersionStore,HomeKey,HomeIo,Addressing,RefWord,CompleteAddressing,ReferenceAddressing,ExternAddressing,MutatorAddressing,ObjectAccessAddressing,HomeAddressing,MvccExternAddressing,VisibilityAddressing,CommitStaging,MvccCommitStaging,VisibilityCommitStaging,RecoveryStaging,GcRecordFormat,GcMovingEpoch,MovingControlRecords,CaptureMoves,PersistentCollector,CollectorTrace,TransactionPersistentGc,TransactionMvccGcView,MarkMeter,TxDurableLogBackend,TxDurableLogFlushOrdering,TxDurableLogObjectHomes,TxDurableLogDirectRecords,TxDurableLogControl,TxDurableLogPublication,TxDurableLogAppend,TxDurableLogTypeLayouts,TxDurableLogRecovery,TxDurableLogGcStream,TxDurableLogGcPages,TxDurableLogGcCopy,TxDurableLogGcRetirement,TxDurableLogTestHooks,DurableRegionStorage,DurableRegionAppend,DurableRegionTypeLayouts,DurableRegionObjectHomes,DurableRegionDirectRecords,DurableRegionControl,DurableRegionPublication,DurableRegionArenas,DurableRegionImage,DurableRegionGcStream,DurableRegionGcCopy,DurableRegionGcRetirement,DurableRegionRecovery,DurableRegionTestHooks,DurableSink,DurableMappedBytes,BlockRegionBackend,PersistentGcRegion,MappedRegionSource,PinSource,SnapshotPinSource,PmemPolicy
python3 "$D/extract.py" "$R/crates/wasmtime/src/runtime" $TRAITS "$O/src.json" | head -1
python3 "$D/gen.py" "$R" "$C" "$O/src.json" "$O/component-interface-reference.html"
python3 "$D/coverage.py" "$O/src.json" "$O/component-interface-reference.html" | head -1
python3 "$D/gen_impl.py" "$R" "$C" "$O/src.json" "$O/component-implementation-reference.html" "$IFACE_URL"
