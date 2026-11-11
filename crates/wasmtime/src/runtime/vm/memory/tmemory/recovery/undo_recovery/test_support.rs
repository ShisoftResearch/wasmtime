//! Actual mapped-byte accounting shared by the undo/PGC gate fixtures.
use super::*;
use crate::runtime::vm::block_region::{
    BlockRegionBackend, FileBackedMemoryBlockRegion, RegionChunk, StorageCoordinationKey,
};
use core::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug)]
pub(crate) struct CountingSource {
    source: Arc<dyn MappedRegionSource>,
    bytes: AtomicU64,
    forbidden: std::sync::Mutex<Vec<(usize, usize)>>,
}
impl CountingSource {
    pub(crate) fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
    pub(crate) fn forbid(&self, at: usize, len: usize) {
        self.forbidden.lock().unwrap().push((at, at + len));
    }
}
impl MappedRegionSource for CountingSource {
    fn storage_coordination_key(&self) -> Result<StorageCoordinationKey> {
        self.source.storage_coordination_key()
    }
    fn storage_coordination_key_for_range(
        &self,
        at: usize,
        len: usize,
    ) -> Result<Option<(StorageCoordinationKey, usize)>> {
        self.source.storage_coordination_key_for_range(at, len)
    }
    fn with_mapped_slice(
        &self,
        at: usize,
        len: usize,
        f: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        self.bytes.fetch_add(len as u64, Ordering::Relaxed);
        ensure!(
            !self
                .forbidden
                .lock()
                .unwrap()
                .iter()
                .any(|&(start, end)| at < end && start < at + len),
            "gate read forbidden obsolete/body payload bytes"
        );
        self.source.with_mapped_slice(at, len, f)
    }
}
struct SourceView<'a> {
    view: BlockRegionBackendView<'a>,
    source: Arc<CountingSource>,
}
impl BlockRegionBackend for SourceView<'_> {
    fn block_size(&self) -> usize {
        self.view.block_size()
    }
    fn num_blocks(&self) -> usize {
        self.view.num_blocks()
    }
    fn bytes_len(&self) -> usize {
        self.view.bytes_len()
    }
    fn line_mark_count(&self) -> usize {
        0
    }
    fn alloc_chunk(&mut self, _: usize) -> Result<RegionChunk> {
        bail!("readonly")
    }
    fn read(&self, at: usize, len: usize) -> Result<Vec<u8>> {
        let mut result = None;
        self.source.with_mapped_slice(at, len, &mut |bytes| {
            result = Some(bytes.to_vec());
            Ok(())
        })?;
        result.context("testreadmissing")
    }
    fn write(&mut self, _: usize, _: &[u8]) -> Result<()> {
        bail!("readonly")
    }
    fn flush(&self, _: usize, _: usize) -> Result<()> {
        bail!("readonly")
    }
    fn fence(&self) -> Result<()> {
        bail!("readonly")
    }
    fn mapped_region_source(&self) -> Option<Arc<dyn MappedRegionSource>> {
        Some(self.source.clone())
    }
}
pub(crate) fn reader(
    regions: &[&FileBackedMemoryBlockRegion],
) -> (GcPageReader, Vec<Arc<CountingSource>>) {
    let mut backends = Vec::new();
    let mut sources = Vec::new();
    for region in regions {
        let source = Arc::new(CountingSource {
            source: region.view().mapped_region_source().unwrap(),
            bytes: AtomicU64::new(0),
            forbidden: std::sync::Mutex::new(Vec::new()),
        });
        let backend = SourceView {
            view: region.view(),
            source: source.clone(),
        };
        backends
            .push(MappedGcReadBackend::from_view(&BlockRegionBackendView::new(&backend)).unwrap());
        sources.push(source);
    }
    (
        GcPageReader::from_mapped_regions(backends).unwrap(),
        sources,
    )
}
pub(crate) fn bytes(sources: &[Arc<CountingSource>]) -> u64 {
    sources.iter().map(|s| s.bytes()).sum()
}
