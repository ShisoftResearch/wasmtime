#!/bin/bash
# Regenerate the Component Interface Reference page from a tree's HEAD.
# usage: build.sh <repo-or-worktree> [out-dir]
# Writes <out-dir> (default <tree>/target/interface-reference)/component-interface-reference.html (and src.json, the extracted traits).
# extract.py reads the code; gen.py writes the page, and gen_graphs.py draws one interface graph per component
# (inline SVG, from the code facts in src.json only, never from doc comments). The output is deterministic.
set -e
D=$(cd "$(dirname "$0")" && pwd); R=$(cd "$1" && pwd); O=${2:-$R/target/interface-reference}; mkdir -p "$O"
C=$(git -C "$R" rev-parse --short=10 HEAD)
TRAITS=TransactionComponents,ConcurrencyControl,Visibility,VisibilityState,ReadBackoff,CommitDriver,LoggingScheme,MvccLoggingScheme,CommitSequence,MvccCommitSequence,VersionStore,HomeKey,HomeIo,Addressing,RefWord,CompleteAddressing,ReferenceAddressing,ExternAddressing,MutatorAddressing,ObjectAccessAddressing,HomeAddressing,MvccExternAddressing,VisibilityAddressing,CommitStaging,MvccCommitStaging,VisibilityCommitStaging,RecoveryStaging,GcRecordFormat,GcMovingEpoch,MovingControlRecords,CaptureMoves,PersistentCollector,CollectorTrace,TransactionPersistentGc,TransactionMvccGcView,MarkMeter,TxDurableLogBackend,TxDurableLogFlushOrdering,TxDurableLogObjectHomes,TxDurableLogDirectRecords,TxDurableLogControl,TxDurableLogPublication,TxDurableLogAppend,TxDurableLogTypeLayouts,TxDurableLogRecovery,TxDurableLogGcStream,TxDurableLogGcPages,TxDurableLogGcCopy,TxDurableLogGcRetirement,TxDurableLogTestHooks,DurableRegionStorage,DurableRegionAppend,DurableRegionTypeLayouts,DurableRegionObjectHomes,DurableRegionDirectRecords,DurableRegionControl,DurableRegionPublication,DurableRegionArenas,DurableRegionImage,DurableRegionGcStream,DurableRegionGcCopy,DurableRegionGcRetirement,DurableRegionRecovery,DurableRegionTestHooks,DurableSink,DurableMappedBytes,BlockRegionBackend,PersistentGcRegion,MappedRegionSource,PinSource,SnapshotPinSource,PmemPolicy
python3 "$D/extract.py" "$R/crates/wasmtime/src/runtime" $TRAITS "$O/src.json" | head -1
python3 "$D/gen.py" "$R" "$C" "$O/src.json" "$O/component-interface-reference.html"
