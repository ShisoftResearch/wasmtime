import sys, textwrap
root = sys.argv[1] + '/crates/wasmtime/src/runtime/transaction/'
def edit(p, old, new, count=1):
    p = root + p
    s = open(p).read()
    assert s.count(old) == count, (p, s.count(old), old[:90])
    open(p, 'w').write(s.replace(old, new))
def guard(block, flag, indent):
    """Wrap an already-indented block in `if !flag { ... }` at `indent` spaces."""
    pad = ' ' * indent
    inner = textwrap.indent(textwrap.dedent(block), pad + '    ')
    return f"{pad}if !{flag} {{\n{inner}{pad}}}\n"
ADM = 'crate::runtime::transaction::UNCHECKED_DIRECT_ADMISSION'
AUT = 'crate::runtime::transaction::UNCHECKED_DIRECT_AUTHENTICATION'

# ---- constants
edit('mod.rs', 'pub(crate) use read_cost_event;\n', '''pub(crate) use read_cost_event;

/// Diagnostic-only and UNSAFE: skip the direct-offset checks that exist because
/// a reference word names storage (segment admission, guard/source binding and
/// owner validation). Shared user permits, CC and language permissions remain.
/// Only for measuring what these checks cost; never enable in a real build.
pub(crate) const UNCHECKED_DIRECT_ADMISSION: bool =
    cfg!(feature = "transaction-diag-unchecked-direct-admission");
/// Diagnostic-only and UNSAFE: skip direct-offset frame authentication (block
/// proofs, chunk framing, header consistency, chain-position and identity
/// checks). Record bounds checks and all decoding remain.
pub(crate) const UNCHECKED_DIRECT_AUTHENTICATION: bool =
    cfg!(feature = "transaction-diag-unchecked-direct-authentication");
''')

# ---- admission
edit('region_runtime.rs', '''            "source admission belongs to another runtime"
        );
        let state = self.lock_gc_state()?;
        ensure!(
            !state.gc_active && state.user_admission_open() && state.active_user_commits > 0,
            "source access requires active user admission"
        );''', f'''            "source admission belongs to another runtime"
        );
        if {ADM} {{
            return Ok(());
        }}
        let state = self.lock_gc_state()?;
        ensure!(
            !state.gc_active && state.user_admission_open() && state.active_user_commits > 0,
            "source access requires active user admission"
        );''')
edit('region_runtime.rs', '''            "source admission belongs to another runtime"
        );
        let state = self.lock_gc_state()?;
        ensure!(
            !state.gc_active && state.user_admission_open() && state.active_user_commits > 0,
            "collective source access requires active user admission"
        );''', f'''            "source admission belongs to another runtime"
        );
        if {ADM} {{
            return Ok(Some(self.0.collective_generation.load(Ordering::Acquire)));
        }}
        let state = self.lock_gc_state()?;
        ensure!(
            !state.gc_active && state.user_admission_open() && state.active_user_commits > 0,
            "collective source access requires active user admission"
        );''')
edit('region_runtime/atomic_read_witness.rs', '''        crate::runtime::transaction::read_cost_event!(LiveAdmissionCheck);
        ensure!(''', f'''        crate::runtime::transaction::read_cost_event!(LiveAdmissionCheck);
        if {ADM} {{
            return Ok(());
        }}
        ensure!(''')
C = 'persist/direct_address/user_read/collective.rs'
edit(C, '''            return Ok(None);
        };
        self.0
            .runtime
            .storage_execution_owner()?
            .validate(&self.0.key)?;
        // Geometry only grows''', '''            return Ok(None);
        };
''' + guard('''self.0
    .runtime
    .storage_execution_owner()?
    .validate(&self.0.key)?;
''', ADM, 8) + '''        // Geometry only grows''')
edit(C, '''        let binding = &segment.binding;
        ensure!(
            binding.nonce == nonce
                && Weak::ptr_eq(&binding.guard, &Arc::downgrade(guard))
                && Arc::ptr_eq(&self.0, &binding.descriptor.0),
            "collective direct revalidation has a foreign guard, source or segment"
        );''', f'''        let binding = &segment.binding;
        if {ADM} {{
            return Ok(true);
        }}
        ensure!(
            binding.nonce == nonce
                && Weak::ptr_eq(&binding.guard, &Arc::downgrade(guard))
                && Arc::ptr_eq(&self.0, &binding.descriptor.0),
            "collective direct revalidation has a foreign guard, source or segment"
        );''')
edit(C, '''        let binding = &segment.binding;
        ensure!(
            binding.nonce == nonce
                && Weak::ptr_eq(&binding.guard, &Arc::downgrade(guard))
                && Arc::ptr_eq(&self.0, &binding.descriptor.0),
            "collective direct scope has a foreign guard, source or segment"
        );
''', '''        let binding = &segment.binding;
''' + guard('''ensure!(
    binding.nonce == nonce
        && Weak::ptr_eq(&binding.guard, &Arc::downgrade(guard))
        && Arc::ptr_eq(&self.0, &binding.descriptor.0),
    "collective direct scope has a foreign guard, source or segment"
);
''', ADM, 8))
edit(C, '''    nonce: u64,
) -> Result<()> {
    ensure!(
        Arc::ptr_eq(binding, &collective.binding)''', f'''    nonce: u64,
) -> Result<()> {{
    if {ADM} {{
        return Ok(());
    }}
    ensure!(
        Arc::ptr_eq(binding, &collective.binding)''')
edit(C, '''    fn check_collective_binding(&self, binding: &Arc<CollectiveBinding>) -> Result<()> {
        let current''', f'''    fn check_collective_binding(&self, binding: &Arc<CollectiveBinding>) -> Result<()> {{
        if {ADM} {{
            return Ok(());
        }}
        let current''')
B = 'persist/direct_address/user_read/borrowed.rs'
edit(B, '''        let descriptor = &self.session.descriptor.0;
        descriptor
            .runtime
            .storage_execution_owner()?
            .validate(&descriptor.key)?;
''', '''        let descriptor = &self.session.descriptor.0;
''' + guard('''descriptor
    .runtime
    .storage_execution_owner()?
    .validate(&descriptor.key)?;
''', ADM, 8))

# ---- authentication
U = 'persist/direct_address/user_read.rs'
edit(U, '''        let record = self.resolve(reference)?;
        ensure!(
            record.identity() == identity,
            "direct reference cached identity does not match child header"
        );
''', '''        let record = self.resolve(reference)?;
''' + guard('''ensure!(
    record.identity() == identity,
    "direct reference cached identity does not match child header"
);
''', AUT, 8))
edit(U, '''        let span = self.session.block_meta(block)?;
        ensure!(
            span.is_active_or_sealed()?
                && span.kind()? == GcBlockKind::ObjectData
                && span.generation == reference.generation(),
            "stale direct block generation or kind"
        );
''', '''        let span = self.session.block_meta(block)?;
''' + guard('''ensure!(
    span.is_active_or_sealed()?
        && span.kind()? == GcBlockKind::ObjectData
        && span.generation == reference.generation(),
    "stale direct block generation or kind"
);
''', AUT, 8))
edit(U, '''            generation: reference.generation(),
        };
        key.validate()?;
''', '''            generation: reference.generation(),
        };
''' + guard('key.validate()?;\n', AUT, 8))
edit(U, '''        let pinned_head = self.session.block_meta(key.chunk)?;
        validate_block(pinned_head, key)?;
''', guard('''let pinned_head = self.session.block_meta(key.chunk)?;
validate_block(pinned_head, key)?;
''', AUT, 8))
edit(U, '''        let chunk = DirectDataChunkHeader::from_bytes(copy_exact::<28>(
            &*descriptor.source,
            base,
            |_| {},
        )?)?;
        let tail = (chunk.tail_block_delta as usize)
            .checked_mul(BLOCK_SIZE)
            .and_then(|n| n.checked_add(chunk.tail_in_block as usize))
            .context("direct tail overflow")?;
        ensure!(
            chunk.magic == DIRECT_DATA_CHUNK_MAGIC
                && chunk.chunk_blocks == key.span_blocks
                && (chunk.tail_in_block as usize) < BLOCK_SIZE
                && tail <= capacity
                && start.checked_sub(base).is_some_and(|n| n >= 28),
            "direct record outside durable chunk tail"
        );
        let chunk_tail = base
            .checked_add(tail)
            .context("direct tail offset overflow")?;
''', f'''        // Unchecked diagnostics bound records by chunk capacity, not the
        // durable chunk tail, and skip the chunk header read.
        let chunk_tail = if {AUT} {{
            chunk_end
        }} else {{
            let chunk = DirectDataChunkHeader::from_bytes(copy_exact::<28>(
                &*descriptor.source,
                base,
                |_| {{}},
            )?)?;
            let tail = (chunk.tail_block_delta as usize)
                .checked_mul(BLOCK_SIZE)
                .and_then(|n| n.checked_add(chunk.tail_in_block as usize))
                .context("direct tail overflow")?;
            ensure!(
                chunk.magic == DIRECT_DATA_CHUNK_MAGIC
                    && chunk.chunk_blocks == key.span_blocks
                    && (chunk.tail_in_block as usize) < BLOCK_SIZE
                    && tail <= capacity
                    && start.checked_sub(base).is_some_and(|n| n >= 28),
                "direct record outside durable chunk tail"
            );
            base.checked_add(tail)
                .context("direct tail offset overflow")?
        }};
''')
edit(U, '''        ensure!(
            outer.role()? == GcDataRecordRole::TObjectPub
                && outer.kind == domain as u16
                && matches!(
                    domain,
                    PackedGranuleDomain::TStruct | PackedGranuleDomain::TArray
                ),
            "direct source is not an object publication"
        );
        ensure!(
            outer.payload_len as usize >= size_of::<TxObjectHeader>(),
            "direct object record is shorter than its header"
        );
''', guard('''ensure!(
    outer.role()? == GcDataRecordRole::TObjectPub
        && outer.kind == domain as u16
        && matches!(
            domain,
            PackedGranuleDomain::TStruct | PackedGranuleDomain::TArray
        ),
    "direct source is not an object publication"
);
ensure!(
    outer.payload_len as usize >= size_of::<TxObjectHeader>(),
    "direct object record is shorter than its header"
);
''', AUT, 8))
edit(U, '''        ensure!(
            header.flags & DIRECT_OBJECT_RECORD_FLAG != 0 && header.flags & CHAIN_RECORD_FLAG != 0,
            "persistent object requires the direct-offset chain format"
        );
        ensure!(
            header.object_id == object
                && header.object_id < (1 << 60)
                && header.version == outer.version
                && header.type_layout_id == outer.type_info
                && header.record_len == u64::from(outer.payload_len),
            "direct object header mismatch"
        );
        ensure!(
            (domain == PackedGranuleDomain::TStruct && header.kind == ObjectKind::Struct as u16)
                || (domain == PackedGranuleDomain::TArray
                    && header.kind == ObjectKind::Array as u16),
            "direct object kind mismatch"
        );
        TypeLayoutId::new(header.type_layout_id).context("direct object layout cannot be zero")?;
''', guard('''ensure!(
    header.flags & DIRECT_OBJECT_RECORD_FLAG != 0 && header.flags & CHAIN_RECORD_FLAG != 0,
    "persistent object requires the direct-offset chain format"
);
ensure!(
    header.object_id == object
        && header.object_id < (1 << 60)
        && header.version == outer.version
        && header.type_layout_id == outer.type_info
        && header.record_len == u64::from(outer.payload_len),
    "direct object header mismatch"
);
ensure!(
    (domain == PackedGranuleDomain::TStruct && header.kind == ObjectKind::Struct as u16)
        || (domain == PackedGranuleDomain::TArray && header.kind == ObjectKind::Array as u16),
    "direct object kind mismatch"
);
TypeLayoutId::new(header.type_layout_id).context("direct object layout cannot be zero")?;
''', AUT, 8))
edit(U, '''            let certificate = record.read_certificate()?;
            ensure!(
                certificate.position.ordinal().is_some(),
                "detached E member cannot navigate a current chain"
            );
''', '''            let certificate = record.read_certificate()?;
''' + guard('''ensure!(
    certificate.position.ordinal().is_some(),
    "detached E member cannot navigate a current chain"
);
''', AUT, 12))
edit(U, '''                CommitState::Committed(timestamp) => {
                    ensure!(
                        timestamp == metadata.timestamp,
                        "direct version timestamp differs from shared decision"
                    );
''', '''                CommitState::Committed(timestamp) => {
''' + guard('''ensure!(
    timestamp == metadata.timestamp,
    "direct version timestamp differs from shared decision"
);
''', AUT, 20))
edit(U, '''            let predecessor = self.resolve_with_cached_identity(previous, identity)?;
            ensure!(
                certificate
                    .position
                    .strictly_after(&predecessor.read_certificate()?.position)?,
                "direct predecessor does not decrease the authenticated chain"
            );
''', '''            let predecessor = self.resolve_with_cached_identity(previous, identity)?;
''' + guard('''ensure!(
    certificate
        .position
        .strictly_after(&predecessor.read_certificate()?.position)?,
    "direct predecessor does not decrease the authenticated chain"
);
''', AUT, 12))
edit(U, '''        let anchor_position = anchor.read_certificate()?.position;
        ensure!(
            anchor_position.ordinal().is_some(),
            "detached E member cannot navigate a current chain"
        );
''', '''        let anchor_position = anchor.read_certificate()?.position;
''' + guard('''ensure!(
    anchor_position.ordinal().is_some(),
    "detached E member cannot navigate a current chain"
);
''', AUT, 8))
edit(U, '''        let mut record = self.resolve_with_cached_identity(first, identity)?;
        ensure!(
            record
                .read_certificate()?
                .position
                .strictly_after(&anchor_position)?,
            "direct first successor does not advance the authenticated chain"
        );
''', '''        let mut record = self.resolve_with_cached_identity(first, identity)?;
''' + guard('''ensure!(
    record
        .read_certificate()?
        .position
        .strictly_after(&anchor_position)?,
    "direct first successor does not advance the authenticated chain"
);
''', AUT, 8))
edit(U, '''            let successor = self.resolve_with_cached_identity(next, identity)?;
            ensure!(
                successor
                    .read_certificate()?
                    .position
                    .strictly_after(&record.read_certificate()?.position)?,
                "direct successor does not advance the authenticated chain"
            );
''', '''            let successor = self.resolve_with_cached_identity(next, identity)?;
''' + guard('''ensure!(
    successor
        .read_certificate()?
        .position
        .strictly_after(&record.read_certificate()?.position)?,
    "direct successor does not advance the authenticated chain"
);
''', AUT, 12))
edit(U, '''        self.copied(8);
        ensure!(
            matches!(
                DirectRef::decode_durable(raw)?,
                DirectRef::Null | DirectRef::Persistent(_)
            ),
            "invalid direct successor word"
        );
''', '''        self.copied(8);
''' + guard('''ensure!(
    matches!(
        DirectRef::decode_durable(raw)?,
        DirectRef::Null | DirectRef::Persistent(_)
    ),
    "invalid direct successor word"
);
''', AUT, 8))
edit(U, '''        self.check_extent(absolute, len)?;
        if len == 0 {
            return Ok(());
        }''', f'''        self.check_extent(absolute, len)?;
        // Unchecked diagnostics keep the extent bound but skip block proofs.
        if len == 0 || {AUT} {{
            return Ok(());
        }}''')
edit(C, '''        // Defence in depth: the complete allocation lies in this segment's
        // published prefix (refreshing the prefix if it grew).
        self.session.geometry_for(frame.end)?;
''', '''        // Defence in depth: the complete allocation lies in this segment's
        // published prefix (refreshing the prefix if it grew).
''' + guard('self.session.geometry_for(frame.end)?;\n', AUT, 8))
edit(B, '''        ensure!(
            certificate.position.ordinal().is_some() && timestamp == metadata.timestamp,
            "borrowed payload lacks committed current membership"
        );
''', guard('''ensure!(
    certificate.position.ordinal().is_some() && timestamp == metadata.timestamp,
    "borrowed payload lacks committed current membership"
);
''', AUT, 8))
edit(B, '''        let (backing, local) = descriptor
            .source
            .storage_coordination_key_for_range(payload_start, len)?
            .context("borrowed payload source lacks authenticated range identity")?;
        ensure!(
            backing == descriptor.key
                && local == payload_start
                && range.backing_key() == &backing
                && range.source_offset() == local
                && range.len() == len,
            "borrowed payload pin changed backing or range"
        );
''', guard('''let (backing, local) = descriptor
    .source
    .storage_coordination_key_for_range(payload_start, len)?
    .context("borrowed payload source lacks authenticated range identity")?;
ensure!(
    backing == descriptor.key
        && local == payload_start
        && range.backing_key() == &backing
        && range.source_offset() == local
        && range.len() == len,
    "borrowed payload pin changed backing or range"
);
''', AUT, 8))
print("all unchecked edits applied")
