use wasmtime_transaction_tools::kotlin_inspect::{KotlinTableShapeReport, inspect_wasm_shape};

#[test]
fn shape_report_counts_wasmgc_struct_and_array_ops() {
    let wat = r#"
        (module
          (import "twasm.marker" "transaction" (func))
          (type $account (struct (field (mut i64))))
          (type $accounts (array (mut (ref null $account))))
          (func (export "make") (result (ref $account))
            (struct.new $account (i64.const 1)))
          (func (export "read") (param (ref $account)) (result i64)
            (struct.get $account 0 (local.get 0)))
          (func (export "write") (param (ref $account))
            (struct.set $account 0 (local.get 0) (i64.const 2)))
          (func (export "array_make") (result (ref $accounts))
            (array.new $accounts (ref.null $account) (i32.const 2)))
          (func (export "array_read") (param (ref $accounts)) (result (ref null $account))
            (array.get $accounts (local.get 0) (i32.const 0)))
          (func (export "array_write") (param (ref $accounts))
            (array.set $accounts (local.get 0) (i32.const 0) (ref.null $account)))
          (func (export "array_len") (param (ref $accounts)) (result i32)
            (array.len (local.get 0))))
    "#;
    let wasm = wat::parse_str(wat).unwrap();
    let report = inspect_wasm_shape(&wasm).unwrap();

    assert_eq!(report.functions, 7);
    assert_eq!(report.gc_struct_types, 1);
    assert_eq!(report.gc_array_types, 1);
    assert_eq!(report.struct_new_ops, 1);
    assert_eq!(report.array_new_ops, 1);
    assert_eq!(report.struct_get_ops, 1);
    assert_eq!(report.struct_set_ops, 1);
    assert_eq!(report.array_get_ops, 1);
    assert_eq!(report.array_set_ops, 1);
    assert_eq!(report.array_len_ops, 1);
    assert_eq!(report.marker_imports, 1);
    assert_eq!(report.ordinary_tables, KotlinTableShapeReport::default());
    assert_eq!(
        report.transactional_tables,
        KotlinTableShapeReport::default()
    );
    assert_eq!(report.call_ref_ops, 0);
    assert_eq!(report.transactional_call_ref_ops, 0);
}

#[test]
fn shape_report_distinguishes_ordinary_and_transactional_table_state() {
    for prefix in ["", "t"] {
        let source = format!(
            r#"
            (module
              (type $signature ({prefix}func))
              (import "env" "table" ({prefix}table $imported 1 {prefix}funcref))
              ({prefix}table $defined 2 {prefix}funcref)
              ({prefix}func $target (type $signature))
              ({prefix}elem ({prefix}table $defined) (i32.const 0) {prefix}func $target)
              ({prefix}elem $passive {prefix}func $target)
              ({prefix}elem declare {prefix}func $target)
              ({prefix}func
                (drop ({prefix}table.get $defined (i32.const 0)))
                ({prefix}table.set $defined (i32.const 0) ({prefix}ref.{prefix}func $target))
                ({prefix}table.init $defined $passive (i32.const 0) (i32.const 0) (i32.const 1))
                ({prefix}table.copy $defined $imported (i32.const 0) (i32.const 0) (i32.const 1))
                ({prefix}table.fill $defined (i32.const 0) ({prefix}ref.{prefix}func $target) (i32.const 1))
                (drop ({prefix}table.grow $defined ({prefix}ref.null {prefix}func) (i32.const 1)))
                (drop ({prefix}table.size $defined))
                ({prefix}elem.drop $passive)
                ({prefix}call_indirect $defined (type $signature) (i32.const 0))
                ({prefix}call_ref $signature ({prefix}ref.{prefix}func $target)))
              ({prefix}func
                (return_{prefix}call_indirect $defined (type $signature) (i32.const 0)))
              ({prefix}func
                (return_{prefix}call_ref $signature ({prefix}ref.{prefix}func $target))))
            "#
        );
        let bytes = wat::parse_str(source).unwrap();
        wasmparser::Validator::new_with_features(wasmparser::WasmFeatures::all())
            .validate_all(&bytes)
            .unwrap();
        let report = inspect_wasm_shape(&bytes).unwrap();
        let (tables, other, reference_calls, other_reference_calls) = if prefix.is_empty() {
            (
                &report.ordinary_tables,
                &report.transactional_tables,
                report.call_ref_ops,
                report.transactional_call_ref_ops,
            )
        } else {
            (
                &report.transactional_tables,
                &report.ordinary_tables,
                report.transactional_call_ref_ops,
                report.call_ref_ops,
            )
        };
        assert_eq!(
            tables,
            &KotlinTableShapeReport {
                defined: 1,
                imported: 1,
                active_segments: 1,
                passive_segments: 1,
                declared_segments: 1,
                get_ops: 1,
                set_ops: 1,
                init_ops: 1,
                copy_ops: 1,
                fill_ops: 1,
                grow_ops: 1,
                size_ops: 1,
                elem_drop_ops: 1,
                indirect_call_ops: 2,
            }
        );
        assert_eq!(other, &KotlinTableShapeReport::default());
        assert_eq!(reference_calls, 2);
        assert_eq!(other_reference_calls, 0);
    }
}

#[test]
fn shape_report_does_not_treat_declared_functions_as_table_initialization() {
    let bytes = wat::parse_str(
        "(module (type $signature (func)) (func $target)
          (elem declare func $target)
          (func (call_ref $signature (ref.func $target))))",
    )
    .unwrap();
    let report = inspect_wasm_shape(&bytes).unwrap();
    assert_eq!(
        report.ordinary_tables,
        KotlinTableShapeReport {
            declared_segments: 1,
            ..KotlinTableShapeReport::default()
        }
    );
    assert_eq!(
        report.transactional_tables,
        KotlinTableShapeReport::default()
    );
    assert_eq!(report.call_ref_ops, 1);
}
