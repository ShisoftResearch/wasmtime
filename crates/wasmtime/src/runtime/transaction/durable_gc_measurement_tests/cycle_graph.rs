//! Dedicated directed ring workload. No reference array or host-held node roots.
use super::*;

pub(super) const GRAPH: &str = r#"
(module
  (rec (type $N (tstruct (field $value (mut i32))
    (field $self (mut (tref null $N))) (field $next (mut (tref null $N))))))
  (pglobal $anchor (mut (tref null $N)) (tref.null $N))
  (pglobal $alias (mut (tref null $N)) (tref.null $N))
  (tfunc $node (param $v i32) (result (tref $N))
    (local $n (tref null $N))
    (local.set $n (tstruct.new $N (local.get $v) (tref.null $N) (tref.null $N)))
    (tstruct.set $N $self (tref.cast_write (local.get $n)) (local.get $n))
    (tref.as_non_null (local.get $n)))
  (tfunc (export "seed") (param $count i32) (param $unused i32) (param $seed i32)
    (local $first (tref null $N)) (local $n (tref null $N))
    (local $new (tref null $N)) (local $i i32)
    (local.set $first (tcall $node (local.get $seed)))
    (local.set $n (local.get $first))
    (local.set $i (i32.const 1))
    (loop $build
      (local.set $new (tcall $node (i32.xor (local.get $seed) (local.get $i))))
      (tstruct.set $N $next (tref.cast_write (local.get $n)) (local.get $new))
      (local.set $n (local.get $new))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $build (i32.lt_u (local.get $i) (local.get $count))))
    (tstruct.set $N $next (tref.cast_write (local.get $n)) (local.get $first))
    (tglobal.set $anchor (local.get $first))
    (tglobal.set $alias (local.get $first)))
  (tfunc (export "clear_primary") (tglobal.set $anchor (tref.null $N)))
  (tfunc (export "drop_cycle")
    (tglobal.set $anchor (tref.null $N))
    (tglobal.set $alias (tref.null $N)))
  (tfunc (export "inspect") (param $count i32) (param $seed i32)
    (result i32 i32 i32 i32 i32 i32 i32)
    (local $first (tref null $N)) (local $n (tref null $N))
    (local $i i32) (local $mask i32) (local $values i32)
    (local $selfs i32) (local $early i32) (local $aliases i32)
    (local.set $mask (i32.add
      (i32.eqz (tref.is_null (tglobal.get $anchor)))
      (i32.shl (i32.eqz (tref.is_null (tglobal.get $alias))) (i32.const 1))))
    (local.set $aliases (i32.const 1))
    (if (i32.eq (local.get $mask) (i32.const 3))
      (then (local.set $aliases (tref.eq (tglobal.get $anchor) (tglobal.get $alias)))))
    (local.set $first (tglobal.get $anchor))
    (if (tref.is_null (local.get $first)) (then (local.set $first (tglobal.get $alias))))
    (if (tref.is_null (local.get $first))
      (then (return (local.get $mask) (i32.const 0) (i32.const 1) (i32.const 1)
        (i32.const 0) (i32.const 0) (local.get $aliases))))
    (local.set $n (local.get $first))
    (local.set $values (i32.const 1))
    (local.set $selfs (i32.const 1))
    (loop $visit
      (if (i32.gt_u (local.get $i) (i32.const 0))
        (then (local.set $early (i32.add (local.get $early)
          (tref.eq (local.get $n) (local.get $first))))))
      (local.set $values (i32.and (local.get $values)
        (i32.eq (tstruct.get $N $value (tref.cast_read (local.get $n)))
          (i32.xor (local.get $seed) (local.get $i)))))
      (local.set $selfs (i32.and (local.get $selfs)
        (tref.eq (local.get $n) (tstruct.get $N $self (tref.cast_read (local.get $n))))))
      (local.set $n (tstruct.get $N $next (tref.cast_read (local.get $n))))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $visit (i32.lt_u (local.get $i) (local.get $count))))
    (local.get $mask) (local.get $i) (local.get $values) (local.get $selfs)
    (local.get $early) (tref.eq (local.get $n) (local.get $first)) (local.get $aliases)))
"#;

#[derive(Clone, Copy)]
pub(super) struct Model {
    nodes: usize,
    seed: i32,
    root_mask: i32,
}

impl Model {
    pub(super) fn new(nodes: usize, seed: u64) -> Self {
        Self {
            nodes,
            seed: seed as i32,
            root_mask: 3,
        }
    }

    pub(super) fn live(self) -> usize {
        if self.root_mask == 0 { 0 } else { self.nodes }
    }

    pub(super) fn json(self) -> Value {
        json!({"shape": "directed_ring", "node_count": self.nodes,
            "expected_reachable_nodes": self.live(), "root_mask": self.root_mask,
            "value_seed_i32": self.seed, "persistent_reference_array": false})
    }

    pub(super) fn checks(self) -> Value {
        let cycle = (self.live() != 0).then_some(true);
        json!({"before_gc": true, "after_gc": true, "after_reopen": true,
            "all_values": true, "self_identity": true, "root_aliases": true,
            "next_edges": cycle, "cycle_closure": cycle, "distinct_cycle_nodes": cycle,
            "no_early_anchor_return": cycle,
            "shared_alias_identity": (self.root_mask == 3).then_some(true),
            "model_live_count": true})
    }

    pub(super) fn mutate(
        &mut self,
        store: &mut Store<()>,
        instance: &Instance,
        round: usize,
        rounds: usize,
    ) -> Result<Vec<Value>> {
        ensure!(
            rounds >= 2 && round < rounds,
            "cycle_graph requires ROUNDS >= 2"
        );
        let target = if round == 0 {
            3
        } else if round + 1 == rounds {
            0
        } else {
            2
        };
        let mut changes = Vec::new();
        if target != self.root_mask {
            let export = if target == 0 {
                "drop_cycle"
            } else {
                "clear_primary"
            };
            instance
                .get_typed_func::<(), ()>(&mut *store, export)?
                .call(&mut *store, ())?;
            changes.push(json!({"operation": export, "root_mask_before": self.root_mask,
                "root_mask_after": target, "reachable_nodes_after": if target == 0 {0} else {self.nodes}}));
            self.root_mask = target;
        }
        Ok(changes)
    }

    pub(super) fn verify(self, store: &mut Store<()>, instance: &Instance) -> Result<Value> {
        let inspect = instance.get_typed_func::<(i32, i32), (i32, i32, i32, i32, i32, i32, i32)>(
            &mut *store,
            "inspect",
        )?;
        let (mask, visited, values, selfs, early, closed, aliases) =
            inspect.call(&mut *store, (self.nodes as i32, self.seed))?;
        ensure!(mask == self.root_mask, "cycle root mask differs from model");
        ensure!(
            visited == self.live() as i32 && values == 1 && selfs == 1,
            "cycle per-node value/self traversal failed"
        );
        ensure!(
            early == 0 && closed == i32::from(self.live() != 0) && aliases == 1,
            "cycle closure, early return or shared alias failed"
        );
        let n = usize::try_from(visited).context("negative cycle traversal count")?;
        Ok(
            json!({"nodes_visited": n, "value_checks": n, "self_identity_checks": n,
            "next_edges_followed": n, "early_return_checks": n.saturating_sub(1),
            "closure_identity_checks": usize::from(n != 0), "root_slots_checked": 2,
            "shared_alias_identity_checks": usize::from(mask == 3), "guest_calls": 1}),
        )
    }

    pub(super) fn verify_objects(self, observed: &Value) -> Result<()> {
        ensure!(
            observed["resident_object_table_live_count"].as_u64() == Some(self.live() as u64),
            "cycle model live count differs from resident/reopened object table"
        );
        Ok(())
    }

    pub(super) fn verify_gc(self, gc: &Value) -> Result<()> {
        let last = gc["calls"]
            .as_array()
            .and_then(|calls| calls.last())
            .context("missing cycle GC report")?;
        ensure!(
            last["complete"] == true && last["marked_objects"].as_u64() == Some(self.live() as u64),
            "cycle model live count differs from complete mark traversal"
        );
        self.verify_objects(&last["store_objects_after"])
    }
}
