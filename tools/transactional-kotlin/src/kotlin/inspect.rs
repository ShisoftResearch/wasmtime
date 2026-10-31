use anyhow::{Context, Result};
use serde::Serialize;
use wasmparser::{
    CompositeInnerType, ElementKind, EntityNamespace, Operator, Parser, Payload, TypeRef,
};

use super::metadata::KotlinSidecar;

#[derive(Debug, Serialize)]
pub struct KotlinInspectReport {
    pub module: String,
    pub persistent_types: usize,
    pub transaction_functions: usize,
    pub roots: usize,
}

#[derive(Debug, Default, Serialize)]
pub struct KotlinWasmShapeReport {
    pub functions: usize,
    pub gc_struct_types: usize,
    pub gc_array_types: usize,
    pub struct_new_ops: usize,
    pub array_new_ops: usize,
    pub struct_get_ops: usize,
    pub struct_set_ops: usize,
    pub array_get_ops: usize,
    pub array_set_ops: usize,
    pub array_len_ops: usize,
    pub marker_imports: usize,
    pub ordinary_tables: KotlinTableShapeReport,
    pub transactional_tables: KotlinTableShapeReport,
    pub call_ref_ops: usize,
    pub transactional_call_ref_ops: usize,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct KotlinTableShapeReport {
    pub defined: usize,
    pub imported: usize,
    pub active_segments: usize,
    pub passive_segments: usize,
    pub declared_segments: usize,
    pub get_ops: usize,
    pub set_ops: usize,
    pub init_ops: usize,
    pub copy_ops: usize,
    pub fill_ops: usize,
    pub grow_ops: usize,
    pub size_ops: usize,
    pub elem_drop_ops: usize,
    pub indirect_call_ops: usize,
}

impl KotlinWasmShapeReport {
    fn tables_mut(&mut self, namespace: EntityNamespace) -> &mut KotlinTableShapeReport {
        match namespace {
            EntityNamespace::Ordinary => &mut self.ordinary_tables,
            EntityNamespace::Transactional => &mut self.transactional_tables,
        }
    }
}

pub fn inspect_sidecar(sidecar: &KotlinSidecar) -> KotlinInspectReport {
    KotlinInspectReport {
        module: sidecar.module.clone(),
        persistent_types: sidecar.persistent_types.len(),
        transaction_functions: sidecar.transaction_functions.len(),
        roots: sidecar.roots.len() + sidecar.globals.len(),
    }
}

pub fn inspect_wasm_shape(bytes: &[u8]) -> Result<KotlinWasmShapeReport> {
    let mut report = KotlinWasmShapeReport::default();

    for payload in Parser::new(0).parse_all(bytes) {
        match payload.context("failed to parse Kotlin wasm payload")? {
            Payload::TypeSection(section) => {
                for group in section {
                    let group = group.context("failed to parse Kotlin wasm type group")?;
                    for ty in group.into_types() {
                        match ty.composite_type.inner {
                            CompositeInnerType::Struct(_) => report.gc_struct_types += 1,
                            CompositeInnerType::Array(_) => report.gc_array_types += 1,
                            _ => {}
                        }
                    }
                }
            }
            Payload::ImportSection(section) => {
                for import in section.into_imports() {
                    let import = import.context("failed to parse Kotlin wasm import")?;
                    if import.module.starts_with("twasm") {
                        report.marker_imports += 1;
                    }
                    match import.ty {
                        TypeRef::Table(_) => report.ordinary_tables.imported += 1,
                        TypeRef::TTable(_) => report.transactional_tables.imported += 1,
                        _ => {}
                    }
                }
            }
            Payload::TableSection(section) => {
                for table in section {
                    let table = table.context("failed to parse Kotlin wasm table")?;
                    report.tables_mut(table.ty.namespace).defined += 1;
                }
            }
            Payload::ElementSection(section) => {
                for segment in section {
                    let segment = segment.context("failed to parse Kotlin wasm element segment")?;
                    let tables = report.tables_mut(segment.namespace);
                    match segment.kind {
                        ElementKind::Active { .. } => tables.active_segments += 1,
                        ElementKind::Passive => tables.passive_segments += 1,
                        ElementKind::Declared => tables.declared_segments += 1,
                    }
                }
            }
            Payload::FunctionSection(section) => {
                report.functions += section.count() as usize;
            }
            Payload::CodeSectionEntry(body) => {
                let mut reader = body
                    .get_operators_reader()
                    .context("failed to read Kotlin wasm operators")?;
                while !reader.eof() {
                    match reader
                        .read()
                        .context("failed to parse Kotlin wasm operator")?
                    {
                        Operator::StructNew { .. } | Operator::StructNewDefault { .. } => {
                            report.struct_new_ops += 1;
                        }
                        Operator::StructGet { .. }
                        | Operator::StructGetS { .. }
                        | Operator::StructGetU { .. } => {
                            report.struct_get_ops += 1;
                        }
                        Operator::StructSet { .. } => {
                            report.struct_set_ops += 1;
                        }
                        Operator::ArrayNew { .. }
                        | Operator::ArrayNewDefault { .. }
                        | Operator::ArrayNewFixed { .. }
                        | Operator::ArrayNewData { .. }
                        | Operator::ArrayNewElem { .. } => {
                            report.array_new_ops += 1;
                        }
                        Operator::ArrayGet { .. }
                        | Operator::ArrayGetS { .. }
                        | Operator::ArrayGetU { .. } => {
                            report.array_get_ops += 1;
                        }
                        Operator::ArraySet { .. } => {
                            report.array_set_ops += 1;
                        }
                        Operator::ArrayLen => {
                            report.array_len_ops += 1;
                        }
                        Operator::TableGet { .. } => report.ordinary_tables.get_ops += 1,
                        Operator::TableSet { .. } => report.ordinary_tables.set_ops += 1,
                        Operator::TableInit { .. } => report.ordinary_tables.init_ops += 1,
                        Operator::TableCopy { .. } => report.ordinary_tables.copy_ops += 1,
                        Operator::TableFill { .. } => report.ordinary_tables.fill_ops += 1,
                        Operator::TableGrow { .. } => report.ordinary_tables.grow_ops += 1,
                        Operator::TableSize { .. } => report.ordinary_tables.size_ops += 1,
                        Operator::ElemDrop { .. } => report.ordinary_tables.elem_drop_ops += 1,
                        Operator::TTableGet { .. } => report.transactional_tables.get_ops += 1,
                        Operator::TTableSet { .. } => report.transactional_tables.set_ops += 1,
                        Operator::TTableInit { .. } => report.transactional_tables.init_ops += 1,
                        Operator::TTableCopy { .. } => report.transactional_tables.copy_ops += 1,
                        Operator::TTableFill { .. } => report.transactional_tables.fill_ops += 1,
                        Operator::TTableGrow { .. } => report.transactional_tables.grow_ops += 1,
                        Operator::TTableSize { .. } => report.transactional_tables.size_ops += 1,
                        Operator::TElemDrop { .. } => {
                            report.transactional_tables.elem_drop_ops += 1
                        }
                        Operator::CallIndirect {
                            table_namespace, ..
                        }
                        | Operator::ReturnCallIndirect {
                            table_namespace, ..
                        }
                        | Operator::TCallIndirect {
                            table_namespace, ..
                        }
                        | Operator::ReturnTCallIndirect {
                            table_namespace, ..
                        } => {
                            report.tables_mut(table_namespace).indirect_call_ops += 1;
                        }
                        Operator::CallRef { .. } | Operator::ReturnCallRef { .. } => {
                            report.call_ref_ops += 1;
                        }
                        Operator::TCallRef { .. } | Operator::ReturnTCallRef { .. } => {
                            report.transactional_call_ref_ops += 1;
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    Ok(report)
}
