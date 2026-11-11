use super::super::{
    DurableGc, GcConfig, GcError, GcGraph, GcPhase, GcView, ReadBudget, ScanRead, SliceBudget,
    SliceError,
};
use super::trace;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::{vec, vec::Vec};

const VIEW: GcView = GcView {
    generation: 17,
    publication_cut: 31,
    birth_frontier: 5,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GraphError {
    Missing(u64),
    Source,
}

#[derive(Clone)]
struct Graph {
    roots: Vec<Option<u64>>,
    edges: BTreeMap<u64, Vec<Option<u64>>>,
    view: GcView,
    full_budget: bool,
    roots_done: bool,
    edge_calls: usize,
}

impl Graph {
    fn new(roots: &[Option<u64>], edges: &[(u64, &[Option<u64>])]) -> Self {
        Self {
            roots: roots.to_vec(),
            edges: edges
                .iter()
                .map(|(id, edges)| (*id, edges.to_vec()))
                .collect(),
            view: VIEW,
            full_budget: true,
            roots_done: false,
            edge_calls: 0,
        }
    }

    fn check(&self, view: GcView, budget: ReadBudget) {
        assert_eq!(view, self.view, "every callback must use this trace's view");
        if self.full_budget {
            assert_eq!(
                budget,
                ReadBudget {
                    bytes: u64::MAX,
                    work: u64::MAX
                }
            );
        }
    }

    fn read(
        &self,
        stream: &[Option<u64>],
        cursor: u64,
        budget: ReadBudget,
    ) -> Result<ScanRead, GraphError> {
        if budget.bytes == 0 || budget.work == 0 {
            return Ok(ScanRead::Yield);
        }
        let index = usize::try_from(cursor).unwrap();
        assert!(index <= stream.len(), "cursor skipped the end validation");
        match stream.get(index) {
            Some(target) => {
                if let Some(id) = target {
                    if !self.edges.contains_key(id) {
                        return Err(GraphError::Missing(*id));
                    }
                }
                Ok(ScanRead::Item {
                    target: *target,
                    next_cursor: cursor + 1,
                    bytes: 1,
                    work: 1,
                })
            }
            None => Ok(ScanRead::End { bytes: 1, work: 1 }),
        }
    }
}

impl GcGraph for Graph {
    type Error = GraphError;

    fn root_at(
        &mut self,
        view: GcView,
        cursor: u64,
        budget: ReadBudget,
    ) -> Result<ScanRead, Self::Error> {
        self.check(view, budget);
        if cursor == 0 {
            self.roots_done = false;
        }
        let read = self.read(&self.roots, cursor, budget)?;
        self.roots_done |= matches!(read, ScanRead::End { .. });
        Ok(read)
    }

    fn edge_at(
        &mut self,
        view: GcView,
        object: u64,
        cursor: u64,
        budget: ReadBudget,
    ) -> Result<ScanRead, Self::Error> {
        self.check(view, budget);
        assert!(
            self.roots_done,
            "enumerate the whole root stream before tracing edges"
        );
        self.edge_calls += 1;
        self.read(
            self.edges.get(&object).ok_or(GraphError::Missing(object))?,
            cursor,
            budget,
        )
    }
}

#[test]
fn exhaustive_graphs_through_four_nodes_and_every_root_subset() {
    for nodes in 0..=4 {
        for mask in 0..(1u32 << (nodes * nodes)) {
            // Independent oracle: reflexive transitive closure of an adjacency
            // matrix, with no worklist, traversal order, or collector state.
            let mut reach = [[false; 4]; 4];
            let mut graph = Graph::new(&[], &[]);
            for from in 0..nodes {
                let mut edges = Vec::new();
                for to in 0..nodes {
                    if mask & (1 << (from * nodes + to)) != 0 {
                        reach[from][to] = true;
                        edges.push(Some(to as u64));
                    }
                }
                graph.edges.insert(from as u64, edges);
                reach[from][from] = true;
            }
            for via in 0..nodes {
                for from in 0..nodes {
                    for to in 0..nodes {
                        let through = reach[from][via] && reach[via][to];
                        reach[from][to] |= through;
                    }
                }
            }
            for roots in 0..(1u32 << nodes) {
                graph.roots = (0..nodes)
                    .filter(|id| roots & (1u32 << *id) != 0)
                    .map(|id| Some(id as u64))
                    .collect();
                let expected = (0..nodes)
                    .filter(|to| {
                        (0..nodes).any(|from| roots & (1 << from) != 0 && reach[from][*to])
                    })
                    .map(|id| id as u64)
                    .collect::<BTreeSet<_>>();
                assert_eq!(
                    trace(&mut graph, VIEW).unwrap(),
                    expected,
                    "nodes={nodes} edges={mask:#x} roots={roots:#x}"
                );
            }
        }
    }
}

#[test]
fn sparse_full_width_ids_aliases_nulls_and_shared_graph_interface() {
    let high = (1u64 << 63) + 19;
    let mut graph = Graph::new(
        &[None, Some(0), Some(0), None, Some(high)],
        &[
            (0, &[None, Some(u64::MAX), Some(u64::MAX)]),
            (u64::MAX, &[Some(0), None]),
            (high, &[Some(high)]),
            (7, &[]),
        ],
    );
    let expected = BTreeSet::from([0, high, u64::MAX]);
    assert_eq!(trace(&mut graph, VIEW).unwrap(), expected);
    // Aliases and cycles must not cause repeated scans of an object's edges.
    assert_eq!(graph.edge_calls, 4 + 3 + 2);

    // The very same adapter implements the pre-existing GcGraph contract;
    // no reference-specific graph or root/edge interpretation is required.
    graph.full_budget = false;
    let mut durable = DurableGc::new(1, VIEW, GcConfig::default(), 0).unwrap();
    durable
        .slice(
            &mut graph,
            SliceBudget {
                edges: 100,
                bytes: 100,
                work: 100,
            },
            0,
        )
        .unwrap();
    assert_eq!(durable.report(0).working.phase, GcPhase::Marked);
    durable.flush(0, |_, _, _| Ok::<_, ()>(())).unwrap();
    for _ in 0..4 {
        if durable
            .checkpoint_step(64 * 1024, |_, _, _| Ok::<_, ()>(()))
            .unwrap()
        {
            assert_eq!(
                durable.live_ids().unwrap().collect::<BTreeSet<_>>(),
                expected
            );
            return;
        }
    }
    panic!("tiny shared-interface fixture did not finish checkpointing");
}

#[test]
fn new_trace_and_view_do_not_reuse_prior_marks_or_cursors() {
    let high = 1u64 << 63;
    let mut graph = Graph::new(&[Some(0)], &[(0, &[Some(u64::MAX)]), (u64::MAX, &[])]);
    assert_eq!(
        trace(&mut graph, VIEW).unwrap(),
        BTreeSet::from([0, u64::MAX])
    );
    graph.view = GcView {
        generation: 18,
        publication_cut: 99,
        birth_frontier: 1,
    };
    graph.roots = vec![None, Some(high)];
    graph.edges = BTreeMap::from([(high, vec![Some(high), None])]);
    let view = graph.view;
    assert_eq!(trace(&mut graph, view).unwrap(), BTreeSet::from([high]));
    graph.roots.clear();
    assert!(trace(&mut graph, view).unwrap().is_empty());
}

#[test]
fn dangling_roots_and_edges_propagate_adapter_errors() {
    let mut graph = Graph::new(&[Some(0), Some(99)], &[(0, &[])]);
    assert!(matches!(
        trace(&mut graph, VIEW),
        Err(SliceError::Graph(GraphError::Missing(99)))
    ));
    assert_eq!(
        graph.edge_calls, 0,
        "a bad root must fail before edge tracing"
    );
    let mut graph = Graph::new(&[Some(0)], &[(0, &[None, Some(99)])]);
    assert!(matches!(
        trace(&mut graph, VIEW),
        Err(SliceError::Graph(GraphError::Missing(99)))
    ));
}

#[derive(Clone, Copy, Debug)]
enum Fault {
    Source,
    StalledCursor,
    BackwardCursor,
    ZeroItemWork,
    ZeroEndWork,
    Yield,
}

struct FaultGraph {
    inner: Graph,
    roots: bool,
    fault: Fault,
}

impl FaultGraph {
    fn bad_read(&self, cursor: u64) -> Result<ScanRead, GraphError> {
        Ok(match self.fault {
            Fault::Source => return Err(GraphError::Source),
            Fault::StalledCursor => ScanRead::Item {
                target: None,
                next_cursor: cursor,
                bytes: 0,
                work: 1,
            },
            Fault::BackwardCursor => ScanRead::Item {
                target: Some(0),
                next_cursor: cursor - 1,
                bytes: 0,
                work: 1,
            },
            Fault::ZeroItemWork => ScanRead::Item {
                target: None,
                next_cursor: cursor + 1,
                bytes: 0,
                work: 0,
            },
            Fault::ZeroEndWork => ScanRead::End { bytes: 0, work: 0 },
            Fault::Yield => ScanRead::Yield,
        })
    }
}

impl GcGraph for FaultGraph {
    type Error = GraphError;

    fn root_at(
        &mut self,
        view: GcView,
        cursor: u64,
        budget: ReadBudget,
    ) -> Result<ScanRead, Self::Error> {
        self.inner.check(view, budget);
        if self.roots && cursor == 1 {
            self.bad_read(cursor)
        } else {
            self.inner.root_at(view, cursor, budget)
        }
    }

    fn edge_at(
        &mut self,
        view: GcView,
        object: u64,
        cursor: u64,
        budget: ReadBudget,
    ) -> Result<ScanRead, Self::Error> {
        self.inner.check(view, budget);
        if !self.roots && cursor == 1 {
            self.bad_read(cursor)
        } else {
            self.inner.edge_at(view, object, cursor, budget)
        }
    }
}

#[test]
fn source_and_progress_failures_after_partial_reads_never_return_marks() {
    for roots in [true, false] {
        for fault in [
            Fault::Source,
            Fault::StalledCursor,
            Fault::BackwardCursor,
            Fault::ZeroItemWork,
            Fault::ZeroEndWork,
            Fault::Yield,
        ] {
            let mut graph = FaultGraph {
                // Cursor 1 is the terminal validation after one valid item.
                inner: Graph::new(&[Some(0)], &[(0, &[Some(0)])]),
                roots,
                fault,
            };
            let result = trace(&mut graph, VIEW);
            if matches!(fault, Fault::Source) {
                assert!(
                    matches!(result, Err(SliceError::Graph(GraphError::Source))),
                    "roots={roots} {fault:?}"
                );
            } else {
                assert!(
                    matches!(result, Err(SliceError::Protocol(GcError::GraphContract))),
                    "roots={roots} {fault:?}"
                );
            }
            // Failure must not poison a later independent trace of this graph.
            assert_eq!(trace(&mut graph.inner, VIEW).unwrap(), BTreeSet::from([0]));
        }
    }
}
