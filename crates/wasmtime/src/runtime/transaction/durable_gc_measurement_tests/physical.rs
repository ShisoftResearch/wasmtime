//! Read-only physical observations of the Store's existing mapped GC reader.
//! No Native create/open/refresh, recovery, allocator action or body decode.
use super::*;
use std::collections::BTreeSet;

mod online;
pub(super) mod stress;

pub(super) fn snapshot(store: &Store<()>) -> Result<Value> {
    let start = Instant::now();
    let state = store.transaction_state();
    let reader = state.durable_log.gc_page_reader()?;
    let mut totals = BTreeMap::<String, u64>::new();
    let mut regions = Vec::new();
    for region in 0..reader.region_count()? {
        regions.push(reader.with_region_view(region, |view| {
            let mut counts = BTreeMap::<String, u64>::new();
            let mut maximum_generation = 0u32;
            for block in 0..view.num_blocks() {
                let meta = view.block_meta(u32::try_from(block)?)?;
                let state = match meta.state()? as u8 {
                    0 => "free_blocks",
                    1 => "active_blocks",
                    2 => "sealed_blocks",
                    3 => "retired_blocks",
                    _ => unreachable!(),
                };
                *counts.entry(state.to_owned()).or_default() += 1;
                maximum_generation = maximum_generation.max(meta.generation);
                if meta.generation != 0 {
                    *counts
                        .entry("blocks_with_nonzero_generation".to_owned())
                        .or_default() += 1;
                }
                if meta.kind()? as u8 == 4 {
                    *counts.entry("metadata_blocks".to_owned()).or_default() += 1;
                } else {
                    *counts.entry(format!("payload_{state}")).or_default() += 1;
                    if meta.is_active_or_sealed()? {
                        *counts
                            .entry("occupied_payload_blocks".to_owned())
                            .or_default() += 1;
                        if meta.chunk_start == block as u32 {
                            *counts
                                .entry("active_or_sealed_extent_heads".to_owned())
                                .or_default() += 1;
                        }
                    }
                }
            }
            for key in [
                "free_blocks",
                "active_blocks",
                "sealed_blocks",
                "retired_blocks",
                "metadata_blocks",
                "payload_free_blocks",
                "payload_active_blocks",
                "payload_sealed_blocks",
                "payload_retired_blocks",
                "occupied_payload_blocks",
                "blocks_with_nonzero_generation",
                "active_or_sealed_extent_heads",
            ] {
                counts.entry(key.to_owned()).or_default();
            }
            counts.insert("total_blocks".to_owned(), u64::try_from(view.num_blocks())?);
            counts.insert(
                "mapped_bytes".to_owned(),
                u64::try_from(
                    view.num_blocks()
                        .checked_mul(view.block_size())
                        .context("mapped measurement overflow")?,
                )?,
            );
            for (name, value) in &counts {
                let sum = totals.entry(name.clone()).or_default();
                *sum = sum.checked_add(*value).context("physical total overflow")?;
            }
            let inc = view.storage_incarnation()?;
            Ok(
                json!({"region": region, "incarnation_high": inc.high, "incarnation_low": inc.low,
                "counts": counts, "max_generation": maximum_generation}),
            )
        })?);
    }
    let mut current_records = 0u64;
    let mut current_encoded_bytes = 0u64;
    let mut current_inner_bytes = 0u64;
    let mut maximum_record_bytes = 0u64;
    let mut missing_sources = 0u64;
    let mut chunks = BTreeSet::new();
    let mut current_regions = BTreeSet::new();
    if let Some(runtime) = state.shared_region_runtime_for_publication() {
        let mut after = None;
        while let Some((id, entry)) = runtime.next_persistent_directory_candidate(after)? {
            let entry = entry.context("measurement runtime metadata disappeared")?;
            current_records = current_records
                .checked_add(1)
                .context("current record count overflow")?;
            if let Some(source) = &entry.record_source {
                let reference = state
                    .durable_log
                    .describe_gc_resident_object_extent(&entry)?
                    .address();
                current_encoded_bytes = current_encoded_bytes
                    .checked_add(u64::from(reference.len))
                    .context("current encoded bytes overflow")?;
                current_inner_bytes = current_inner_bytes
                    .checked_add(source.location.record_len)
                    .context("current inner bytes overflow")?;
                maximum_record_bytes = maximum_record_bytes.max(u64::from(reference.len));
                current_regions.insert(reference.region);
                chunks.insert((
                    reference.incarnation_high,
                    reference.incarnation_low,
                    reference.region,
                    reference.chunk,
                    reference.generation,
                ));
            } else {
                missing_sources += 1;
            }
            after = Some(id);
        }
    }
    Ok(json!({"regions": regions, "totals": totals,
        "runtime_current": {"records": current_records, "encoded_record_bytes": current_encoded_bytes,
            "inner_record_bytes": current_inner_bytes, "max_encoded_record_bytes": maximum_record_bytes,
            "distinct_backing_chunks": chunks.len(), "records_without_mapped_source": missing_sources,
            "regions_with_current_records": current_regions},
        "store_objects": store_objects(store), "observation_elapsed_ns": nanos(start)?,
        "scope": "raw per-block durable metadata, including intermediate slice state; Metadata is a subset of raw Active/Sealed/etc, payload_* excludes Metadata; current records are resident Runtime metadata, not a fresh liveness trace",
        "observer": "existing gc_page_reader plus Runtime metadata cursor and authenticated resident-source describe_gc_resident_object_extent; synchronous O(mapped blocks + resident records), observer I/O belongs to scenario overhead",
        "unsupported": {"actual_device_bytes": null, "physical_resident_ram_bytes": null,
            "gc_component_peak_rss_bytes": null, "owner_total_peak_bytes": null}}))
}

#[derive(Default)]
pub(super) struct Peak {
    samples: u64,
    maxima: BTreeMap<String, u64>,
}
impl Peak {
    pub(super) fn observe(&mut self, sample: &Value) -> Result<()> {
        self.samples = self
            .samples
            .checked_add(1)
            .context("physical sample count overflow")?;
        for (group, object) in [
            ("physical", &sample["totals"]),
            ("runtime_current", &sample["runtime_current"]),
            ("heap", &sample["store_objects"]["heap_usage"]),
        ] {
            for (key, value) in object
                .as_object()
                .context("invalid physical snapshot group")?
            {
                if let Some(value) = value.as_u64() {
                    let maximum = self.maxima.entry(format!("{group}.{key}")).or_default();
                    *maximum = (*maximum).max(value);
                }
            }
        }
        Ok(())
    }
    pub(super) fn json(&self) -> Value {
        json!({"samples": self.samples, "maxima": self.maxima,
            "scope": "max of observed before/after-GC-call counters; not an internal instantaneous peak or process RSS attribution"})
    }
}
