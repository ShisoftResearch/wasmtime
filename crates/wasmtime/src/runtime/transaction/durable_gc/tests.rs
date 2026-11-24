use super::*;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec;
use alloc::vec::Vec;

type Log = Vec<(u64, u64, Vec<u8>)>;

#[derive(Default)]
struct Graph {
    roots: Vec<u64>,
    edges: BTreeMap<u64, Vec<Option<u64>>>,
    calls: usize,
    cursors: Vec<(u64, u64)>,
}

impl Graph {
    fn new(roots: &[u64], edges: &[(u64, &[Option<u64>])]) -> Self {
        Self {
            roots: roots.to_vec(),
            edges: edges
                .iter()
                .map(|(id, edges)| (*id, edges.to_vec()))
                .collect(),
            ..Self::default()
        }
    }

    fn read(target: Option<Option<u64>>, cursor: u64, budget: ReadBudget) -> ScanRead {
        if budget.work < 1 || budget.bytes < 8 {
            return ScanRead::Yield;
        }
        match target {
            Some(target) => ScanRead::Item {
                target,
                next_cursor: cursor + 1,
                bytes: 8,
                work: 1,
            },
            None => ScanRead::End { bytes: 8, work: 1 },
        }
    }

    fn oracle(&self) -> BTreeSet<u64> {
        let mut found = BTreeSet::new();
        let mut pending = self.roots.clone();
        while let Some(id) = pending.pop() {
            if found.insert(id) {
                pending.extend(self.edges[&id].iter().filter_map(|id| *id));
            }
        }
        found
    }
}

impl GcGraph for Graph {
    type Error = &'static str;

    fn root_at(
        &mut self,
        _: GcView,
        cursor: u64,
        budget: ReadBudget,
    ) -> Result<ScanRead, Self::Error> {
        self.calls += 1;
        let target = self.roots.get(cursor as usize).copied();
        if target.is_some_and(|id| !self.edges.contains_key(&id)) {
            return Err("invalid root");
        }
        Ok(Self::read(target.map(Some), cursor, budget))
    }

    fn edge_at(
        &mut self,
        _: GcView,
        object: u64,
        cursor: u64,
        budget: ReadBudget,
    ) -> Result<ScanRead, Self::Error> {
        self.calls += 1;
        self.cursors.push((object, cursor));
        let edges = self.edges.get(&object).ok_or("invalid object")?;
        let target = edges.get(cursor as usize).copied();
        if target
            .flatten()
            .is_some_and(|id| !self.edges.contains_key(&id))
        {
            return Err("invalid edge");
        }
        Ok(Self::read(target, cursor, budget))
    }
}

fn config() -> GcConfig {
    GcConfig {
        max_batch_bytes: 256,
        max_batch_work: 7,
        max_buffered_age: 1000,
    }
}

fn budget() -> SliceBudget {
    SliceBudget {
        edges: 2,
        bytes: 16,
        work: 2,
    }
}

fn start(config: GcConfig) -> DurableGc {
    DurableGc::start(
        u64::MAX,
        GcView {
            generation: 17,
            publication_cut: 31,
            birth_frontier: u64::MAX,
        },
        config,
        0,
    )
    .unwrap()
}

fn append(log: &mut Log, epoch: u64, sequence: u64, payload: &[u8]) -> Result<(), ()> {
    log.push((epoch, sequence, payload.to_vec()));
    Ok(())
}

fn flush(gc: &mut DurableGc, log: &mut Log) {
    gc.flush(0, |e, s, p| append(log, e, s, p)).unwrap();
}

fn checkpoint(gc: &mut DurableGc, log: &mut Log, bytes: usize) {
    while !gc
        .checkpoint_step(bytes, |e, s, p| append(log, e, s, p))
        .unwrap()
    {}
}

fn replay(log: &Log, config: GcConfig) -> Result<DurableGc, GcError> {
    let mut recovery = GcRecovery::new(config)?;
    for (e, s, p) in log {
        recovery.replay_committed(*e, *s, p)?;
    }
    recovery.finish(0)
}

fn trace(gc: &mut DurableGc, graph: &mut Graph, log: &mut Log) {
    for _ in 0..100_000 {
        if matches!(gc.working.phase, GcPhase::Marked | GcPhase::Complete) {
            flush(gc, log);
            return;
        }
        let report = gc.slice(graph, budget(), 0).unwrap();
        assert!(report.edges <= 2 && report.bytes <= 16 && report.work <= 2);
        if gc.flush_reason(0, false).is_some() {
            flush(gc, log);
        }
    }
    panic!("trace failed to make progress");
}

fn finish(gc: &mut DurableGc, graph: &mut Graph, log: &mut Log) {
    trace(gc, graph, log);
    checkpoint(gc, log, HEADER + CHECKSUM + ENTRY_BOUND);
    assert!(gc.complete());
    assert_eq!(
        gc.live_ids().unwrap().collect::<BTreeSet<_>>(),
        graph.oracle()
    );
}

#[test]
fn cycles_aliases_nulls_and_full_width_ids() {
    let mut graph = Graph::new(
        &[0, 0, u64::MAX],
        &[
            (0, &[Some(0), Some(u64::MAX), None]),
            (u64::MAX, &[Some(0), Some(2)]),
            (2, &[Some(u64::MAX)]),
            (3, &[]),
        ],
    );
    let mut gc = start(config());
    let mut log = Vec::new();
    finish(&mut gc, &mut graph, &mut log);
    assert_eq!(gc.epoch(), u64::MAX);
    assert_eq!(gc.liveness_evidence().unwrap().live_objects, 3);
    let recovered = replay(&log, config()).unwrap();
    assert_eq!(recovered.report(0), gc.report(0));
    assert_eq!(recovered.liveness_evidence(), gc.liveness_evidence());
}

#[test]
fn working_frontier_is_not_durable_and_slices_batch() {
    let mut graph = Graph::new(&[1], &[(1, &[Some(1); 20])]);
    let mut gc = start(config());
    let mut log = Vec::new();
    gc.slice(&mut graph, budget(), 0).unwrap();
    assert_eq!(gc.report(0).durable, None);
    assert_eq!(gc.report(0).working.discovered, 1);
    assert!(!gc.complete());
    assert!(gc.live_ids().is_none());
    flush(&mut gc, &mut log);
    let committed = gc.report(0).durable.unwrap();
    for _ in 0..3 {
        gc.slice(&mut graph, budget(), 0).unwrap();
    }
    assert_eq!(gc.report(0).durable, Some(committed));
    assert_eq!(gc.report(0).buffered_work, 6);
    assert_eq!(gc.updates.len(), 1);
    flush(&mut gc, &mut log);
    assert_eq!(log.len(), 2);
    assert_eq!(gc.report(0).durable, Some(gc.report(0).working));
    finish(&mut gc, &mut graph, &mut log);
    assert!(log.iter().filter(|(_, _, p)| p[5] <= 1).count() < graph.calls);
}

#[test]
fn huge_array_resumes_exact_cursor_without_redecoding() {
    let mut graph = Graph::new(&[9], &[(9, &vec![Some(9); 100_000])]);
    let mut gc = start(GcConfig {
        max_batch_work: 100,
        ..config()
    });
    let mut log = Vec::new();
    for _ in 0..500 {
        gc.slice(&mut graph, budget(), 0).unwrap();
        if gc.flush_reason(0, false).is_some() {
            flush(&mut gc, &mut log);
        }
    }
    flush(&mut gc, &mut log);
    let cursor = gc.committed.objects[&9].cursor;
    assert!(cursor > 900 && cursor < 100_000);
    let mut gc = replay(&log, config()).unwrap();
    graph.cursors.clear();
    gc.slice(&mut graph, budget(), 0).unwrap();
    assert_eq!(graph.cursors[0], (9, cursor));
    assert!(graph.cursors.iter().all(|(_, c)| *c >= cursor));
    finish(&mut gc, &mut graph, &mut log);
}

#[test]
fn paged_roots_resume_and_checkpoint_retains_root_flags() {
    let mut graph = Graph {
        roots: (0..500).collect(),
        edges: (0..500).map(|id| (id, Vec::new())).collect(),
        ..Graph::default()
    };
    let mut gc = start(config());
    let mut log = Vec::new();
    for _ in 0..15 {
        gc.slice(&mut graph, budget(), 0).unwrap();
        if gc.flush_reason(0, false).is_some() {
            flush(&mut gc, &mut log);
        }
    }
    flush(&mut gc, &mut log);
    let cut = gc.report(0).working.root_cursor;
    assert!(cut > 0 && cut < 500);
    let first = log.len();
    checkpoint(&mut gc, &mut log, 180);
    let mut gc = replay(&log[first..].to_vec(), config()).unwrap();
    assert_eq!(gc.report(0).working.root_cursor, cut);
    assert!(gc.working.objects.values().all(|p| p.root));
    let mut tail = log[first..].to_vec();
    finish(&mut gc, &mut graph, &mut tail);
}

#[test]
fn age_byte_work_and_explicit_flush_triggers_are_independent() {
    let mut graph = Graph::new(&[1], &[(1, &[Some(1); 40])]);
    let mut age = start(GcConfig {
        max_buffered_age: 5,
        ..config()
    });
    assert_eq!(age.flush_reason(4, false), None);
    assert_eq!(age.flush_reason(5, false), Some(FlushReason::Age));
    assert_eq!(age.flush_reason(0, true), Some(FlushReason::Explicit));
    let mut log = Vec::new();
    flush(&mut age, &mut log);
    age.slice(&mut graph, budget(), 20).unwrap();
    assert_eq!(age.flush_reason(24, false), None);
    assert_eq!(age.flush_reason(25, false), Some(FlushReason::Age));

    let mut work = start(GcConfig {
        max_batch_work: 3,
        ..config()
    });
    work.slice(
        &mut graph,
        SliceBudget {
            edges: 100,
            bytes: 800,
            work: 100,
        },
        0,
    )
    .unwrap();
    assert_eq!(work.report(0).buffered_work, 3);
    assert_eq!(work.flush_reason(0, false), Some(FlushReason::Work));

    let mut bytes = start(GcConfig {
        max_batch_bytes: HEADER + CHECKSUM + 2 * ENTRY_BOUND,
        ..config()
    });
    bytes.slice(&mut graph, budget(), 0).unwrap();
    assert_eq!(bytes.flush_reason(0, false), Some(FlushReason::Bytes));
    flush(&mut bytes, &mut log);
    assert!(log.last().unwrap().2.len() <= bytes.config.max_batch_bytes);
}

#[test]
fn slice_bytes_work_and_edge_limits_and_read_yield() {
    let mut graph = Graph::new(&[1], &[(1, &[Some(1); 10])]);
    let mut gc = start(config());
    let report = gc
        .slice(
            &mut graph,
            SliceBudget {
                edges: 100,
                bytes: 7,
                work: 100,
            },
            0,
        )
        .unwrap();
    assert!(report.read_yielded);
    assert_eq!(report.work, 0);
    let report = gc
        .slice(
            &mut graph,
            SliceBudget {
                edges: 100,
                bytes: 8,
                work: 100,
            },
            0,
        )
        .unwrap();
    assert_eq!((report.edges, report.bytes, report.work), (1, 8, 1));
    let report = gc
        .slice(
            &mut graph,
            SliceBudget {
                edges: 1,
                bytes: 100,
                work: 100,
            },
            0,
        )
        .unwrap();
    assert_eq!(report.edges, 1);
    let report = gc
        .slice(
            &mut graph,
            SliceBudget {
                edges: 100,
                bytes: 100,
                work: 1,
            },
            0,
        )
        .unwrap();
    assert_eq!(report.work, 1);
    let report = gc
        .slice(
            &mut graph,
            SliceBudget {
                edges: 0,
                bytes: 100,
                work: 1,
            },
            0,
        )
        .unwrap();
    assert_eq!(report, SliceReport::default());
}

#[test]
fn tighter_resume_policy_accepts_old_large_batches_and_continues() {
    let old = GcConfig {
        max_batch_bytes: 4096,
        max_batch_work: 200,
        ..config()
    };
    let new = GcConfig {
        max_batch_bytes: 162,
        max_batch_work: 1,
        ..config()
    };
    let mut graph = Graph {
        roots: (0..100).collect(),
        edges: (0..100).map(|id| (id, Vec::new())).collect(),
        ..Graph::default()
    };
    let mut gc = start(old);
    let mut log = Vec::new();
    gc.slice(
        &mut graph,
        SliceBudget {
            edges: 70,
            bytes: 560,
            work: 70,
        },
        0,
    )
    .unwrap();
    flush(&mut gc, &mut log);
    assert!(log[0].2.len() > new.max_batch_bytes);
    assert!(gc.committed.work > new.max_batch_work);
    let historical = log.len();
    let mut recovered = replay(&log, new).unwrap();
    finish(&mut recovered, &mut graph, &mut log);
    assert!(
        log[historical..]
            .iter()
            .all(|(_, _, p)| p.len() <= new.max_batch_bytes)
    );
    assert_eq!(
        replay(&log, new).unwrap().liveness_evidence(),
        recovered.liveness_evidence()
    );
}

#[test]
fn uncertain_sink_stops_until_replay_whether_committed_or_not() {
    for did_commit in [false, true] {
        let mut graph = Graph::new(&[1], &[(1, &[Some(1); 3])]);
        let mut gc = start(config());
        let mut log = Vec::new();
        flush(&mut gc, &mut log);
        gc.slice(&mut graph, budget(), 0).unwrap();
        let before = gc.report(0).durable;
        let error = gc
            .flush(0, |e, s, p| {
                if did_commit {
                    log.push((e, s, p.to_vec()));
                }
                Err("uncertain")
            })
            .unwrap_err();
        assert!(matches!(error, FlushError::Sink("uncertain")));
        assert_eq!(gc.report(0).durable, before);
        assert!(gc.report(0).requires_replay);
        assert!(matches!(
            gc.slice(&mut graph, budget(), 0),
            Err(SliceError::Protocol(GcError::RequiresReplay))
        ));
        assert!(matches!(
            gc.flush(0, |_, _, _| Ok::<_, ()>(())),
            Err(FlushError::Protocol(GcError::RequiresReplay))
        ));
        assert!(gc.liveness_evidence().is_none());
        let mut recovered = replay(&log, config()).unwrap();
        finish(&mut recovered, &mut graph, &mut log);
    }
}

#[test]
fn checkpoint_is_bounded_frozen_and_restores_without_prior_logs() {
    let mut graph = Graph::new(&[1], &[(1, &[Some(2), Some(3)]), (2, &[]), (3, &[])]);
    let mut gc = start(config());
    let mut log = Vec::new();
    trace(&mut gc, &mut graph, &mut log);
    assert_eq!(gc.working.phase, GcPhase::Marked);
    assert!(!gc.complete());
    let first = log.len();
    let limit = HEADER + CHECKSUM + ENTRY_BOUND;
    assert!(
        !gc.checkpoint_step(limit, |e, s, p| append(&mut log, e, s, p))
            .unwrap()
    );
    assert!(matches!(
        gc.slice(&mut graph, budget(), 0),
        Err(SliceError::Protocol(GcError::CheckpointActive))
    ));
    assert!(!gc.complete());
    checkpoint(&mut gc, &mut log, limit);
    assert!(log[first..].iter().all(|(_, _, p)| p.len() <= limit));
    assert_eq!(log.len() - first, 4);
    let recovered = replay(&log[first..].to_vec(), config()).unwrap();
    assert_eq!(
        recovered.live_ids().unwrap().collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(recovered.liveness_evidence(), gc.liveness_evidence());
}

#[test]
fn incomplete_checkpoint_falls_back_to_full_log_and_allows_progress() {
    let mut graph = Graph::new(
        &[1],
        &[(1, &[Some(2), Some(3), Some(1)]), (2, &[]), (3, &[])],
    );
    let mut gc = start(config());
    let mut log = Vec::new();
    gc.slice(&mut graph, budget(), 0).unwrap();
    flush(&mut gc, &mut log);
    let first = log.len();
    assert!(
        !gc.checkpoint_step(HEADER + CHECKSUM + ENTRY_BOUND, |e, s, p| append(
            &mut log, e, s, p
        ))
        .unwrap()
    );
    assert_eq!(
        replay(&log[first..].to_vec(), config()).unwrap_err(),
        GcError::Incomplete
    );
    let mut recovered = replay(&log, config()).unwrap();
    assert!(!recovered.report(0).checkpoint_active);
    recovered.slice(&mut graph, budget(), 0).unwrap();
    flush(&mut recovered, &mut log);
    assert_eq!(log.last().unwrap().2[5], 1);
    let mut recovered = replay(&log, config()).unwrap();
    finish(&mut recovered, &mut graph, &mut log);
    assert!(replay(&log, config()).unwrap().complete());
}

#[test]
fn interrupted_checkpoint_can_restart_and_uncertain_publication_recovers() {
    let mut graph = Graph::new(&[1], &[(1, &[Some(2)]), (2, &[])]);
    let mut gc = start(config());
    let mut log = Vec::new();
    trace(&mut gc, &mut graph, &mut log);
    gc.checkpoint_step(141, |e, s, p| append(&mut log, e, s, p))
        .unwrap();
    let mut gc = replay(&log, config()).unwrap();
    gc.checkpoint_step(141, |e, s, p| append(&mut log, e, s, p))
        .unwrap();
    gc.checkpoint_step(141, |e, s, p| append(&mut log, e, s, p))
        .unwrap();
    let error = gc
        .checkpoint_step(141, |e, s, p| {
            append(&mut log, e, s, p).unwrap();
            Err("after commit")
        })
        .unwrap_err();
    assert!(matches!(error, FlushError::Sink(_)));
    assert!(!gc.complete());
    let recovered = replay(&log, config()).unwrap();
    assert!(recovered.complete());
    assert_eq!(
        recovered.live_ids().unwrap().collect::<Vec<_>>(),
        vec![1, 2]
    );
}

#[test]
fn empty_graph_has_completed_checkpoint_evidence() {
    let mut gc = start(config());
    let mut graph = Graph::default();
    let mut log = Vec::new();
    finish(&mut gc, &mut graph, &mut log);
    let evidence = gc.liveness_evidence().unwrap();
    assert_eq!(evidence.live_objects, 0);
    let only_manifest = vec![log.last().unwrap().clone()];
    let recovered = replay(&only_manifest, config()).unwrap();
    assert!(recovered.complete());
    assert_eq!(recovered.live_ids().unwrap().count(), 0);
}

#[test]
fn replay_duplicates_are_idempotent_including_older_records() {
    let mut graph = Graph::new(&[1], &[(1, &[Some(1); 15])]);
    let mut gc = start(config());
    let mut log = Vec::new();
    finish(&mut gc, &mut graph, &mut log);
    let mut recovery = GcRecovery::new(config()).unwrap();
    for (e, s, p) in &log {
        recovery.replay_committed(*e, *s, p).unwrap();
        recovery.replay_committed(*e, *s, p).unwrap();
    }
    for (e, s, p) in log.iter().rev() {
        recovery.replay_committed(*e, *s, p).unwrap();
    }
    assert_eq!(recovery.finish(0).unwrap().report(0), gc.report(0));
}

#[test]
fn repeated_crashes_repeat_only_uncommitted_bounded_work() {
    let mut graph = Graph::new(
        &[1, 2],
        &[(1, &[Some(2); 70]), (2, &[Some(3)]), (3, &[Some(1)])],
    );
    let mut gc = start(config());
    let mut log = Vec::new();
    flush(&mut gc, &mut log);
    for turn in 0..1000 {
        if gc.working.phase == GcPhase::Marked {
            break;
        }
        gc.slice(&mut graph, budget(), 0).unwrap();
        if turn % 3 == 0 && gc.dirty {
            let working = gc.report(0).working.work;
            let durable = gc.report(0).durable.unwrap().work;
            assert!(working - durable <= config().max_batch_work);
            gc = replay(&log, config()).unwrap();
            assert_eq!(gc.report(0).working.work, durable);
        } else if turn % 3 == 2 || gc.flush_reason(0, false).is_some() {
            flush(&mut gc, &mut log);
            gc = replay(&log, config()).unwrap();
        }
    }
    finish(&mut gc, &mut graph, &mut log);
}

fn resign(payload: &mut [u8]) {
    let len = payload.len() - CHECKSUM;
    let value = checksum(&payload[..len]);
    payload[len..].copy_from_slice(&value.to_le_bytes());
}

#[test]
fn corruption_gaps_epoch_schema_and_checkpoint_integrity_are_rejected() {
    let mut graph = Graph::new(&[1, 2], &[(1, &[Some(2); 12]), (2, &[])]);
    let mut gc = start(config());
    let mut log = Vec::new();
    finish(&mut gc, &mut graph, &mut log);
    for index in 0..log.len() {
        for byte in 0..log[index].2.len() {
            let mut changed = log.clone();
            changed[index].2[byte] ^= 1;
            assert!(replay(&changed, config()).is_err());
        }
    }
    for index in 1..log.len() - 1 {
        let mut changed = log.clone();
        changed.remove(index);
        assert!(replay(&changed, config()).is_err());
    }
    let mut changed = log.clone();
    changed[0].0 ^= 1;
    assert_eq!(replay(&changed, config()).unwrap_err(), GcError::Sequence);
    let mut changed = log.clone();
    changed[0].2[4] = 9;
    resign(&mut changed[0].2);
    assert_eq!(
        replay(&changed, config()).unwrap_err(),
        GcError::SchemaVersion
    );
    let first_chunk = log.iter().position(|(_, _, p)| p[5] == 2).unwrap();
    let mut changed = log.clone();
    changed[first_chunk].2[HEADER + 1] ^= 4;
    resign(&mut changed[first_chunk].2);
    assert!(replay(&changed, config()).is_err());
    let mut recovery = GcRecovery::new(config()).unwrap();
    recovery
        .replay_committed(log[0].0, log[0].1, &log[0].2)
        .unwrap();
    let mut corrupt = log[1].2.clone();
    corrupt[10] ^= 1;
    assert!(
        recovery
            .replay_committed(log[1].0, log[1].1, &corrupt)
            .is_err()
    );
    assert_eq!(recovery.finish(0).unwrap_err(), GcError::RequiresReplay);
}

#[test]
fn malformed_graph_never_completes() {
    for roots in [true, false] {
        let mut graph = if roots {
            Graph::new(&[999], &[])
        } else {
            Graph::new(&[1], &[(1, &[Some(999)])])
        };
        let mut gc = start(config());
        let mut saw_error = false;
        for _ in 0..4 {
            if gc.slice(&mut graph, budget(), 0).is_err() {
                saw_error = true;
                break;
            }
        }
        assert!(saw_error && gc.report(0).requires_replay);
        assert!(gc.live_ids().is_none());
    }
}

#[test]
fn dishonest_callback_budget_and_cursor_are_rejected() {
    struct Bad(ScanRead);
    impl GcGraph for Bad {
        type Error = ();
        fn root_at(&mut self, _: GcView, _: u64, _: ReadBudget) -> Result<ScanRead, ()> {
            Ok(self.0)
        }
        fn edge_at(&mut self, _: GcView, _: u64, _: u64, _: ReadBudget) -> Result<ScanRead, ()> {
            unreachable!()
        }
    }
    for read in [
        ScanRead::Item {
            target: Some(1),
            next_cursor: 0,
            bytes: 0,
            work: 1,
        },
        ScanRead::End { bytes: 17, work: 1 },
        ScanRead::End { bytes: 0, work: 3 },
        ScanRead::End { bytes: 0, work: 0 },
    ] {
        let mut gc = start(config());
        assert!(matches!(
            gc.slice(&mut Bad(read), budget(), 0),
            Err(SliceError::Protocol(GcError::GraphContract))
        ));
        assert!(gc.report(0).requires_replay);
    }
}

#[test]
fn exhaustive_three_node_graphs_and_every_committed_crash_prefix() {
    for edge_mask in 0..512u16 {
        for root_mask in 0..8u8 {
            let mut graph = Graph::default();
            for id in 0..3 {
                if root_mask & (1 << id) != 0 {
                    graph.roots.push(id);
                }
                graph.edges.insert(
                    id,
                    (0..3)
                        .filter(|child| edge_mask & (1 << (id * 3 + child)) != 0)
                        .map(Some)
                        .collect(),
                );
            }
            let mut gc = start(GcConfig {
                max_batch_work: 3,
                ..config()
            });
            let mut log = Vec::new();
            finish(&mut gc, &mut graph, &mut log);
            for end in 1..=log.len() {
                let mut prefix = log[..end].to_vec();
                let mut resumed = replay(&prefix, gc.config).unwrap();
                finish(&mut resumed, &mut graph, &mut prefix);
                assert_eq!(
                    resumed.live_ids().unwrap().collect::<BTreeSet<_>>(),
                    graph.oracle()
                );
            }
        }
    }
}

#[test]
fn marking_checkpoint_restores_pending_cursor_and_replays_later_tail() {
    let mut graph = Graph::new(
        &[1],
        &[(1, &[Some(2), Some(1), Some(2), Some(1)]), (2, &[])],
    );
    let mut gc = start(config());
    let mut log = Vec::new();
    gc.slice(&mut graph, budget(), 0).unwrap();
    gc.slice(&mut graph, budget(), 0).unwrap();
    flush(&mut gc, &mut log);
    assert_eq!(gc.working.phase, GcPhase::Marking);
    assert_eq!(gc.working.objects[&1].cursor, 2);
    let first = log.len();
    checkpoint(&mut gc, &mut log, 141);
    let mut recovered = replay(&log[first..].to_vec(), config()).unwrap();
    assert_eq!(recovered.report(0), gc.report(0));
    graph.cursors.clear();
    recovered.slice(&mut graph, budget(), 0).unwrap();
    assert_eq!(graph.cursors[0], (1, 2));
    flush(&mut recovered, &mut log);
    let mut recovered = replay(&log[first..].to_vec(), config()).unwrap();
    finish(&mut recovered, &mut graph, &mut log);
    assert!(replay(&log, config()).unwrap().complete());
    assert!(replay(&log[first..].to_vec(), config()).unwrap().complete());
}

#[test]
fn committed_semantic_corruption_poisoning_is_sticky() {
    let mut graph = Graph::new(&[1], &[(1, &[Some(1); 20])]);
    let mut gc = start(config());
    let mut log = Vec::new();
    finish(&mut gc, &mut graph, &mut log);
    for corrupt in 0..5 {
        let mut changed = log.clone();
        let progress = changed.iter().position(|(_, _, p)| p[5] == 1).unwrap();
        let payload = &mut changed[progress].2;
        match corrupt {
            0 => payload[6] = 3,
            1 => payload[48..56].copy_from_slice(&0u64.to_le_bytes()),
            2 => payload[56..64].copy_from_slice(&0u64.to_le_bytes()),
            3 => payload[HEADER + 1] |= 1,
            4 => payload[HEADER + 2] = 0,
            _ => unreachable!(),
        }
        resign(payload);
        assert!(replay(&changed, config()).is_err());
    }
}

#[test]
fn invalid_limits_and_sequence_overflow_fail_before_sink() {
    for config in [
        GcConfig {
            max_batch_bytes: 161,
            ..config()
        },
        GcConfig {
            max_batch_bytes: MAX_RECORD_BYTES + 1,
            ..config()
        },
        GcConfig {
            max_batch_work: 0,
            ..config()
        },
    ] {
        assert_eq!(
            DurableGc::new(0, GcView::default(), config, 0).unwrap_err(),
            GcError::InvalidConfig
        );
    }
    let mut gc = start(config());
    gc.next_sequence = u64::MAX;
    assert!(matches!(
        gc.flush(0, |_, _, _| -> Result<(), ()> {
            panic!("sink must not run")
        }),
        Err(FlushError::Protocol(GcError::Overflow))
    ));
}
