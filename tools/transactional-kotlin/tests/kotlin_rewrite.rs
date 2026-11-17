use std::borrow::Cow;
use std::collections::BTreeMap;
use twasm_kotlin::kotlin_metadata::{
    KotlinCopyableSource, KotlinCopyableType, KotlinField, KotlinFieldKind, KotlinGcWasmCapture,
    KotlinPersistentKind, KotlinPersistentType, KotlinRoot, KotlinSidecar, parse_kotlin_sidecar,
};
use twasm_kotlin::kotlin_rewrite::rewrite_kotlin_module;
use wasmparser::{
    CompositeInnerType, ElementItems, EntityNamespace, ExternalKind, Parser, Payload, TypeRef,
    Validator,
};

const TRANSACTION_OBJECTS_CUSTOM_SECTION: &str = "shisoft.transaction.objects";

#[derive(Default, Debug, Eq, PartialEq)]
struct TransactionObjects {
    memories: Vec<u32>,
    globals: Vec<u32>,
    functions: Vec<u32>,
    tables: Vec<u32>,
}

fn sidecar(
    persistent_types: Vec<KotlinPersistentType>,
    transaction_functions: &[&str],
    roots: Vec<KotlinRoot>,
) -> KotlinSidecar {
    KotlinSidecar::new(
        "fixture",
        persistent_types,
        transaction_functions
            .iter()
            .map(|name| (*name).to_string())
            .collect(),
        roots,
    )
}

fn struct_type(name: &str) -> KotlinPersistentType {
    struct_type_with_fields(
        name,
        vec![KotlinField {
            name: "balance".into(),
            kind: KotlinFieldKind::I64,
            r#type: None,
            nullable: false,
        }],
    )
}

fn struct_type_with_fields(name: &str, fields: Vec<KotlinField>) -> KotlinPersistentType {
    KotlinPersistentType {
        name: name.into(),
        kind: KotlinPersistentKind::Struct,
        fields,
        element: None,
    }
}

fn array_type(name: &str) -> KotlinPersistentType {
    array_type_with_element(
        name,
        KotlinField {
            name: "element".into(),
            kind: KotlinFieldKind::I32,
            r#type: None,
            nullable: false,
        },
    )
}

fn array_type_with_element(name: &str, element: KotlinField) -> KotlinPersistentType {
    KotlinPersistentType {
        name: name.into(),
        kind: KotlinPersistentKind::Array,
        fields: vec![],
        element: Some(element),
    }
}

fn scalar_field(name: &str, kind: KotlinFieldKind) -> KotlinField {
    KotlinField {
        name: name.into(),
        kind,
        r#type: None,
        nullable: false,
    }
}

fn ref_field(name: &str, target: &str, nullable: bool) -> KotlinField {
    KotlinField {
        name: name.into(),
        kind: KotlinFieldKind::Ref,
        r#type: Some(target.into()),
        nullable,
    }
}

fn nullable_ref_field(name: &str, target: &str) -> KotlinField {
    ref_field(name, target, true)
}

fn copyable_struct(name: &str, fields: Vec<KotlinField>) -> KotlinCopyableType {
    KotlinCopyableType {
        name: name.into(),
        kind: KotlinPersistentKind::Struct,
        fields,
        element: None,
        source: KotlinCopyableSource::TxCopyable,
    }
}

#[test]
fn rewrite_rejects_transaction_markers_that_bypass_cleanup() {
    for (body, expected) in [
        ("call $end", "unmatched Kotlin transaction end"),
        ("call $begin", "unterminated Kotlin transaction block"),
        (
            "call $begin call $begin call $end call $end",
            "nested Kotlin transaction",
        ),
        (
            "call $begin return call $end",
            "Kotlin return cannot bypass",
        ),
        (
            "block call $begin br 0 call $end end",
            "Kotlin branch cannot bypass",
        ),
        (
            "block call $begin i32.const 1 br_if 0 call $end end",
            "Kotlin branch cannot bypass",
        ),
        (
            "block call $begin i32.const 0 br_table 0 0 call $end end",
            "Kotlin branch cannot bypass",
        ),
        (
            "i32.const 1 call $abort",
            "Kotlin transaction abort requires",
        ),
    ] {
        let input = wat::parse_str(format!(
            r#"(module
            (import "twasm.transaction" "begin" (func $begin))
            (import "twasm.transaction" "end" (func $end))
            (import "twasm.transaction" "abort" (func $abort (param i32)))
            (func (export "run") {body}))"#
        ))
        .unwrap();
        let error = rewrite_kotlin_module(&input, &sidecar(vec![], &[], vec![])).unwrap_err();
        assert!(
            format!("{error:#}").contains(expected),
            "body={body}, error={error:#}"
        );
    }
}

#[test]
fn rewrite_tracks_exception_frames_before_transaction_markers() {
    let input = wat::parse_str(
        r#"(module
          (import "twasm.transaction" "begin" (func $begin))
          (import "twasm.transaction" "end" (func $end))
          (func (export "run")
            block (result i32)
              try_table
                i32.const 1
                i32.const 2
                i32.add
                drop
              end
              block
                nop
                call $begin
                call $end
              end
              i32.const 0
            end
            drop))"#,
    )
    .unwrap();
    let (output, _) = rewrite_kotlin_module(&input, &sidecar(vec![], &[], vec![])).unwrap();
    assert_valid_module(&output);
}

#[test]
fn rewrite_validates_checked_transaction_end_signature() {
    for signature in ["", "(param i32) (result i32)", "(result i64)"] {
        let input = wat::parse_str(format!(
            r#"
            (module
              (import "twasm.transaction" "end_result" (func {signature})))
        "#
        ))
        .unwrap();
        let error = rewrite_kotlin_module(&input, &sidecar(vec![], &[], vec![])).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("invalid Kotlin transaction marker signature")
        );
    }
}

#[test]
fn rewrite_report_rejects_missing_transaction_function() {
    let input = wat::parse_str(
        r#"
            (module
              (func (export "not_transfer")))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(vec![], &["transfer"], vec![]);

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(err.contains("transaction function transfer was not found"));
}

#[test]
fn rewrite_rejects_obsolete_transaction_object_metadata() {
    let mut module = wasm_encoder::Module::new();
    module.section(&wasm_encoder::CustomSection {
        name: Cow::Borrowed(TRANSACTION_OBJECTS_CUSTOM_SECTION),
        data: Cow::Borrowed(&[1]),
    });

    let err = rewrite_kotlin_module(&module.finish(), &sidecar(vec![], &[], vec![]))
        .unwrap_err()
        .to_string();

    assert!(
        err.contains("obsolete shisoft.transaction.objects"),
        "{err}"
    );
}

#[test]
fn rewrite_report_records_transaction_function_names() {
    let input = wat::parse_str(
        r#"
            (module
              (func (export "transfer")))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(vec![], &["transfer"], vec![]);

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();

    assert_eq!(report.transaction_functions, vec!["transfer"]);
    assert_eq!(report.rewritten_tfuncs, 1);
    assert_eq!(transaction_objects(&output).functions, vec![0]);
}

#[test]
fn rewrite_report_records_transaction_function_name_section_matches() {
    let input = wat::parse_str(
        r#"
            (module
              (func $transfer))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(vec![], &["transfer"], vec![]);

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();

    assert_eq!(report.transaction_functions, vec!["transfer"]);
    assert_eq!(report.rewritten_tfuncs, 1);
    assert_eq!(transaction_objects(&output).functions, vec![0]);
}

#[test]
fn generic_wasmgc_mode_allows_roots_and_refs_to_runtime_gc_types() {
    let input = wat::parse_str(
        r#"
        (module
          (type $String (struct (field (mut i32))))
          (type $Profile (struct (field (mut (ref null $String)))))
          (func (export "publish")))
        "#,
    )
    .unwrap();
    let sidecar = parse_kotlin_sidecar(
        br#"{
          "version": 1,
          "module": "generic",
          "gcWasm": { "capture": "allModuleGcTypes", "denyTypes": [] },
          "persistentTypes": [],
          "transactionFunctions": ["publish"],
          "roots": [
            { "name": "profile", "type": "Profile", "nullable": true }
          ]
        }"#
        .as_slice(),
    )
    .unwrap();

    let (_output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();

    assert_eq!(report.persistent_types, 2);
}

#[test]
fn generic_wasmgc_mode_marks_unnamed_module_gc_types_persistent() {
    let input = wat::parse_str(
        r#"
        (module
          (type $Named (struct))
          (type (array (mut i32)))
          (func (export "publish")))
        "#,
    )
    .unwrap();
    let sidecar = parse_kotlin_sidecar(
        br#"{
          "version": 1,
          "module": "generic",
          "gcWasm": { "capture": "allModuleGcTypes", "denyTypes": [] },
          "persistentTypes": [],
          "transactionFunctions": ["publish"],
          "roots": []
        }"#
        .as_slice(),
    )
    .unwrap();

    let (_output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();

    assert_eq!(report.persistent_types, 2);
}

fn all_module_gc_sidecar() -> KotlinSidecar {
    parse_kotlin_sidecar(
        br#"{
        "version": 1, "module": "generic",
        "gcWasm": { "capture": "allModuleGcTypes", "denyTypes": [] },
        "persistentTypes": [], "transactionFunctions": [], "roots": []
    }"#
        .as_slice(),
    )
    .unwrap()
}

#[test]
fn annotated_globals_with_the_same_type_have_distinct_slots() {
    let metadata = parse_kotlin_sidecar(br#"{
        "version": 1, "module": "globals",
        "persistentTypes": [{"name":"Account", "kind":"struct", "fields":[{"name":"balance", "kind":"i64", "nullable":false}]}],
        "transactionFunctions": [], "roots": [],
        "globals": [
            {"name":"global.0", "type":"Account", "nullable":false, "getter":"get0", "setter":"set0", "initialized":"0"},
            {"name":"global.1", "type":"Account", "nullable":false, "getter":"get1", "setter":"set1", "initialized":"1", "persistent":false}
        ]
    }"#.as_slice()).unwrap();
    let input = wat::parse_str(
        r#"(module
        (type $Account (struct (field $balance (mut i64))))
        (import "twasm.global.initialized" "0" (func $initialized0 (result i32)))
        (import "twasm.global.initialized" "1" (func $initialized1 (result i32)))
        (import "twasm.transaction" "begin" (func $begin))
        (import "twasm.transaction" "end" (func $end))
        (func (export "get0") (result (ref null $Account)) unreachable)
        (func (export "set0") (param (ref $Account)) unreachable)
        (func (export "get1") (result (ref $Account)) unreachable)
        (func (export "set1") (param (ref $Account)) unreachable)
        (func (export "initialize")
            call $begin
            call $initialized0 drop
            call $initialized1 drop
            call $end))"#,
    )
    .unwrap();
    let (output, _) = rewrite_kotlin_module(&input, &metadata).unwrap();
    assert_valid_module(&output);
    let text = wasmprinter::print_bytes(&output).unwrap();
    assert!(text.contains("tglobal.get 0"));
    assert!(text.contains("tglobal.get 1"));
    assert!(text.contains("tglobal.set 0"));
    assert!(text.contains("tglobal.set 1"));
    assert!(text.contains("tref.as_non_null"));
    assert!(!text.contains("twasm.global.initialized"));
    let persistent = Parser::new(0)
        .parse_all(&output)
        .filter_map(|payload| {
            if let Payload::GlobalSection(section) = payload.unwrap() {
                Some(
                    section
                        .into_iter()
                        .map(|global| global.unwrap().ty.persistent)
                        .collect::<Vec<_>>(),
                )
            } else {
                None
            }
        })
        .flatten()
        .collect::<Vec<_>>();
    assert_eq!(persistent, [true, false]);
}

#[test]
fn annotated_global_bindings_require_matching_accessors() {
    let metadata = parse_kotlin_sidecar(br#"{
        "version":1, "module":"globals",
        "persistentTypes":[{"name":"Account", "kind":"struct", "fields":[{"name":"balance", "kind":"i64", "nullable":false}]}],
        "transactionFunctions":[], "roots":[],
        "globals":[{"name":"global.0", "type":"Account", "nullable":false, "getter":"get0", "setter":"set0", "initialized":"0"}]
    }"#.as_slice()).unwrap();
    let input =
        wat::parse_str("(module (type $Account (struct (field $balance (mut i64)))))").unwrap();
    let error = rewrite_kotlin_module(&input, &metadata).unwrap_err();
    assert!(format!("{error:#}").contains("missing or ambiguous TxnPersistent accessor get0"));
}

#[test]
fn generic_wasmgc_rewrites_recursive_callable_globals_and_keeps_host_abi() {
    let input = wat::parse_str(
        r#"
        (module
          (rec
            (type $object (struct (field (ref null $callable))))
            (type $callable (func (param (ref null $object)) (result i32))))
          (import "env" "host" (func $host (type $callable)))
          (global $vtable (ref $object) (struct.new $object (ref.func $invoke)))
          (elem declare func $invoke)
          (func $invoke (type $callable) i32.const 42)
          (func (export "run") (result i32)
            ref.null $object
            global.get $vtable
            struct.get $object 0
            call_ref $callable))
    "#,
    )
    .unwrap();
    let (output, _) = rewrite_kotlin_module(&input, &all_module_gc_sidecar()).unwrap();
    assert_valid_module(&output);
    let text = wasmprinter::print_bytes(&output).unwrap();
    assert!(text.contains("tcall_ref"));
    assert!(text.contains("tref.tfunc"));
    assert!(text.contains("tstruct.new"));
    assert!(text.contains("(import \"env\" \"host\" (func"));
}

#[test]
fn generic_wasmgc_validation_error_identifies_named_and_unnamed_functions() {
    for (name, expected) in [("$outside", "outside"), ("", "unnamed")] {
        let input = wat::parse_str(format!(
            r#"
            (module
              (type $bytes (array (mut i8)))
              (import "twasm.transaction" "begin" (func $begin))
              (import "twasm.transaction" "end" (func $end))
              (data "abc")
              (func {name} (export "run") (result i32)
                i32.const 0 i32.const 3 array.new_data $bytes 0 drop
                call $begin
                call $end
                i32.const 1))
            "#
        ))
        .unwrap();
        let error = rewrite_kotlin_module(&input, &all_module_gc_sidecar()).unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains(&format!("in function 0 ({expected})")),
            "{message}"
        );
        assert!(
            message.contains(
                "transactional control effect is only permitted in a transaction context"
            ),
            "{message}"
        );
    }
}

#[test]
fn generic_wasmgc_rewrites_bulk_arrays_and_mirrors_passive_data() {
    let input = wat::parse_str(
        r#"
        (module
          (type $bytes (array (mut i8)))
          (data "abc")
          (func (export "data") (result (ref $bytes))
            i32.const 0 i32.const 3 array.new_data $bytes 0)
          (func (export "copy") (param (ref $bytes) (ref $bytes))
            local.get 0 i32.const 0 local.get 1 i32.const 0 i32.const 3
            array.copy $bytes $bytes
            local.get 0 i32.const 0 i32.const 65 i32.const 1 array.fill $bytes
            local.get 0 i32.const 0 i32.const 0 i32.const 1 array.init_data $bytes 0))
    "#,
    )
    .unwrap();
    let (output, _) = rewrite_kotlin_module(&input, &all_module_gc_sidecar()).unwrap();
    assert_valid_module(&output);
    let text = wasmprinter::print_bytes(&output).unwrap();
    for op in [
        "tarray.copy",
        "tarray.fill",
        "tarray.init_data",
        "tarray.new_data",
        "(tdata",
    ] {
        assert!(text.contains(op), "missing {op}");
    }
}

#[test]
fn generic_wasmgc_rejects_dropped_mirrored_data() {
    let input = wat::parse_str(
        r#"
        (module
          (type $bytes (array (mut i8)))
          (data "abc")
          (func (export "data") (result (ref $bytes))
            i32.const 0 i32.const 3 array.new_data $bytes 0
            data.drop 0))
    "#,
    )
    .unwrap();
    let error = rewrite_kotlin_module(&input, &all_module_gc_sidecar()).unwrap_err();
    assert!(error.to_string().contains("dropped ordinary data segment"));
}

#[test]
fn generic_wasmgc_mode_rejects_denied_runtime_gc_root_types() {
    let input = wat::parse_str(
        r#"
        (module
          (type $Hidden (struct))
          (global $source (ref null $Hidden)
            ref.null $Hidden)
          (func (export "publish")
            global.get $source
            drop))
        "#,
    )
    .unwrap();
    let sidecar = parse_kotlin_sidecar(
        br#"{
          "version": 1,
          "module": "generic",
          "gcWasm": { "capture": "allModuleGcTypes", "denyTypes": ["Hidden"] },
          "persistentTypes": [],
          "transactionFunctions": ["publish"],
          "roots": [
            { "name": "hidden", "type": "Hidden", "nullable": true }
          ]
        }"#
        .as_slice(),
    )
    .unwrap();

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(err.contains("denied") || err.contains("unmapped"), "{err}");
}

#[test]
fn generic_wasmgc_mode_rejects_denied_explicit_persistent_types() {
    let input = wat::parse_str(
        r#"
        (module
          (type $Hidden (struct))
          (func (export "publish")))
        "#,
    )
    .unwrap();
    let sidecar = parse_kotlin_sidecar(
        br#"{
          "version": 1,
          "module": "generic",
          "gcWasm": { "capture": "allModuleGcTypes", "denyTypes": ["Hidden"] },
          "persistentTypes": [
            { "name": "Hidden", "kind": "struct", "fields": [] }
          ],
          "transactionFunctions": ["publish"],
          "roots": []
        }"#
        .as_slice(),
    )
    .unwrap();

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(err.contains("denied"), "{err}");
}

#[test]
fn generic_wasmgc_mode_resolves_runtime_gc_field_ref_targets() {
    let input = wat::parse_str(
        r#"
        (module
          (type $String (struct (field (mut i32))))
          (type $Profile (struct (field (mut (ref null $String)))))
          (func (export "publish")))
        "#,
    )
    .unwrap();
    let sidecar = parse_kotlin_sidecar(
        br#"{
          "version": 1,
          "module": "generic",
          "gcWasm": { "capture": "allModuleGcTypes", "denyTypes": [] },
          "persistentTypes": [
            {
              "name": "Profile",
              "kind": "struct",
              "fields": [
                { "name": "name", "kind": "ref", "type": "String", "nullable": true }
              ]
            }
          ],
          "transactionFunctions": ["publish"],
          "roots": []
        }"#
        .as_slice(),
    )
    .unwrap();

    let (_output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();

    assert_eq!(report.persistent_types, 2);
}

#[test]
fn generic_wasmgc_rewrites_helpers_reachable_from_transaction_functions() {
    let input = wat::parse_str(
        r#"
        (module
          (type $String (struct (field (mut i32))))
          (type $List (array (mut (ref null $String))))
          (func $push (param $list (ref $List)) (param $value (ref null $String))
            local.get $list
            i32.const 0
            local.get $value
            array.set $List)
          (func (export "publish") (param $list (ref $List))
            local.get $list
            i32.const 7
            struct.new $String
            call $push))
        "#,
    )
    .unwrap();
    let sidecar = parse_kotlin_sidecar(
        br#"{
          "version": 1,
          "module": "generic-closure",
          "gcWasm": { "capture": "allModuleGcTypes", "denyTypes": [] },
          "persistentTypes": [],
          "transactionFunctions": ["publish"],
          "roots": []
        }"#
        .as_slice(),
    )
    .unwrap();

    let (output, _) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();
    assert!(printed.contains("tarray.set"), "{printed}");
    assert!(transaction_objects(&output).functions.len() >= 2);
}

#[test]
fn transaction_helpers_shared_with_initializers_still_rewrite_on_transaction_path() {
    let input = wat::parse_str(
        r#"
        (module
          (type $Obj (struct (field (mut i64))))
          (func $_initializeModule (param $obj (ref null $Obj))
            local.get $obj
            i64.const 1
            call $helper)
          (func $helper (param $obj (ref null $Obj)) (param $value i64)
            local.get $obj
            local.get $value
            struct.set $Obj 0)
          (func $transfer (export "transfer") (param $obj (ref null $Obj))
            local.get $obj
            i64.const 2
            call $helper))
        "#,
    )
    .unwrap();
    let sidecar = parse_kotlin_sidecar(
        br#"{
          "version": 1,
          "module": "shared-helper",
          "gcWasm": { "capture": "allModuleGcTypes", "denyTypes": [] },
          "persistentTypes": [],
          "transactionFunctions": ["transfer"],
          "roots": []
        }"#
        .as_slice(),
    )
    .unwrap();

    let (output, _) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();
    assert_valid_module(&output);

    assert!(printed.contains("tstruct.set"), "{printed}");
}

#[test]
fn rewrite_lowers_inline_root_markers_for_distinct_root_types() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Unit (struct))
              (type $Bank (struct))
              (type $Vault (struct))
              (tag $error)
              (func (export "kotlin.Unit_getInstance") (result (ref null $Unit))
                ref.null $Unit)
              (func $installBank (param $bank (ref null $Bank)) (result (ref null $Unit))
                block (result (ref null $Unit))
                  local.get $bank
                  local.set $bank
                  i32.const 658
                  drop
                  block
                    throw $error
                  end
                  unreachable
                end)
              (func $readVault (result (ref null $Vault))
                block (result (ref null $Vault))
                  i32.const 659
                  drop
                  block
                    throw $error
                  end
                  unreachable
                end))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![
            struct_type_with_fields("Bank", vec![]),
            struct_type_with_fields("Vault", vec![]),
        ],
        &[],
        vec![
            KotlinRoot {
                name: "bank".into(),
                r#type: "Bank".into(),
                nullable: true,
            },
            KotlinRoot {
                name: "vault".into(),
                r#type: "Vault".into(),
                nullable: true,
            },
        ],
    );

    let (output, _) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();
    assert_valid_module(&output);

    assert_eq!(
        transaction_objects(&output),
        TransactionObjects {
            memories: vec![],
            globals: vec![0, 1],
            functions: vec![0, 1, 2],
            tables: vec![],
        }
    );
    assert!(printed.contains("tglobal.set 0"), "{printed}");
    assert!(printed.contains("tglobal.get 1"), "{printed}");
}

#[test]
fn rewrite_preserves_persistent_constructor_result_for_inline_root_marker() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Unit (struct))
              (type $Bank (struct))
              (tag $error)
              (func (export "kotlin.Unit_getInstance") (result (ref null $Unit))
                ref.null $Unit)
              (func $"Bank.<init>" (param $this (ref null $Bank)) (result (ref null $Bank))
                local.get $this
                ref.is_null
                if
                  struct.new $Bank
                  local.set $this
                end
                local.get $this)
              (func (export "install") (result (ref null $Unit))
                (local $bank (ref null $Bank))
                ref.null none
                call $"Bank.<init>"
                local.set $bank
                block (result (ref null $Unit))
                  local.get $bank
                  local.set $bank
                  i32.const 658
                  drop
                  block
                    throw $error
                  end
                  unreachable
                end))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type_with_fields("Bank", vec![])],
        &["install"],
        vec![KotlinRoot {
            name: "bank".into(),
            r#type: "Bank".into(),
            nullable: true,
        }],
    );

    let (output, _) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();
    assert_valid_module(&output);

    assert!(printed.contains("tglobal.set 0"), "{printed}");
}

#[test]
fn rewrite_does_not_lower_non_marker_throw_blocks_with_shifted_literals() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Unit (struct))
              (type $Bank (struct))
              (type $String (struct))
              (type $Any (struct))
              (type $IllegalStateException (struct))
              (tag $error)
              (func (export "kotlin.Unit_getInstance") (result (ref null $Unit))
                ref.null $Unit)
              (func $_stringLiteralLatin1 (param i32) (result (ref null $String))
                ref.null $String)
              (func $kotlin.String.plus
                    (param (ref null $String) (ref null $Any))
                    (result (ref null $String))
                ref.null $String)
              (func $"kotlin.IllegalStateException.<init>"
                    (param (ref null $IllegalStateException))
                    (result (ref null $IllegalStateException))
                ref.null $IllegalStateException)
              (func $notSetRoot (param $bank (ref null $Bank)) (result (ref null $Unit))
                block (result (ref null $Unit))
                  local.get $bank
                  local.set $bank
                  i32.const 696
                  call $_stringLiteralLatin1
                  drop
                  ref.null $String
                  ref.null $Any
                  call $kotlin.String.plus
                  drop
                  ref.null $IllegalStateException
                  call $"kotlin.IllegalStateException.<init>"
                  drop
                  block
                    throw $error
                  end
                  unreachable
                end)
              (func $notGetRoot (result (ref null $Bank))
                block (result (ref null $Bank))
                  i32.const 697
                  call $_stringLiteralLatin1
                  drop
                  ref.null $String
                  ref.null $Any
                  call $kotlin.String.plus
                  drop
                  ref.null $IllegalStateException
                  call $"kotlin.IllegalStateException.<init>"
                  drop
                  block
                    throw $error
                  end
                  unreachable
                end))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type_with_fields("Bank", vec![])],
        &[],
        vec![KotlinRoot {
            name: "bank".into(),
            r#type: "Bank".into(),
            nullable: true,
        }],
    );

    let (output, _) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let text = wasmprinter::print_bytes(&output).unwrap();
    assert!(text.contains("throw"));
    assert!(!text.contains("tglobal.get"));
    assert!(!text.contains("tglobal.set"));
}

#[test]
fn rewrite_rejects_ambiguous_inline_root_marker_type() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Unit (struct))
              (type $Bank (struct))
              (tag $error)
              (func (export "kotlin.Unit_getInstance") (result (ref null $Unit))
                ref.null $Unit)
              (func $readBank (result (ref null $Bank))
                block (result (ref null $Bank))
                  i32.const 659
                  drop
                  block
                    throw $error
                  end
                  unreachable
                end))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type_with_fields("Bank", vec![])],
        &[],
        vec![
            KotlinRoot {
                name: "primary".into(),
                r#type: "Bank".into(),
                nullable: true,
            },
            KotlinRoot {
                name: "secondary".into(),
                r#type: "Bank".into(),
                nullable: true,
            },
        ],
    );

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(err.contains("ambiguous Kotlin root marker"), "{err}");
}

#[test]
fn rewrite_lowers_same_type_root_marker_imports() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Unit (struct))
              (type $Bank (struct))
              (import "twasm.root.set" "primary"
                (func $set_primary (param (ref null $Bank)) (result (ref null $Unit))))
              (import "twasm.root.get" "secondary"
                (func $get_secondary (result (ref null $Bank))))
              (import "env" "observe"
                (func $observe (param (ref null $Bank))))
              (tag $error)
              (func (export "kotlin.Unit_getInstance") (result (ref null $Unit))
                ref.null $Unit)
              (func $installPrimary (param $bank (ref null $Bank)) (result (ref null $Unit))
                local.get $bank
                call $set_primary)
              (func $readSecondary (result (ref null $Bank))
                call $get_secondary)
              (func $passToEnv (param $bank (ref null $Bank))
                local.get $bank
                call $observe))
            "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type_with_fields("Bank", vec![])],
        &[],
        vec![
            KotlinRoot {
                name: "primary".into(),
                r#type: "Bank".into(),
                nullable: true,
            },
            KotlinRoot {
                name: "secondary".into(),
                r#type: "Bank".into(),
                nullable: true,
            },
        ],
    );

    let (output, _) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();
    assert_valid_module(&output);
    assert_eq!(marker_import_count(&output), 0);

    assert_eq!(
        transaction_objects(&output),
        TransactionObjects {
            memories: vec![],
            globals: vec![0, 1],
            functions: vec![0, 1, 2, 3, 4],
            tables: vec![],
        }
    );
    assert!(printed.contains("tglobal.set 0"), "{printed}");
    assert!(printed.contains("tglobal.get 1"), "{printed}");
}

#[test]
fn rewrite_lowers_inline_and_explicit_root_markers_together() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Unit (struct))
              (type $Bank (struct))
              (type $Vault (struct))
              (import "twasm.root.get" "bank"
                (func $get_bank (result (ref null $Bank))))
              (tag $error)
              (func (export "kotlin.Unit_getInstance") (result (ref null $Unit))
                ref.null $Unit)
              (func $installVault (param $vault (ref null $Vault)) (result (ref null $Unit))
                block (result (ref null $Unit))
                  local.get $vault
                  local.set $vault
                  i32.const 658
                  drop
                  block
                    throw $error
                  end
                  unreachable
                end)
              (func $readBank (result (ref null $Bank))
                call $get_bank))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![
            struct_type_with_fields("Bank", vec![]),
            struct_type_with_fields("Vault", vec![]),
        ],
        &[],
        vec![
            KotlinRoot {
                name: "bank".into(),
                r#type: "Bank".into(),
                nullable: true,
            },
            KotlinRoot {
                name: "vault".into(),
                r#type: "Vault".into(),
                nullable: true,
            },
        ],
    );

    let (output, _) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();
    assert_valid_module(&output);
    assert_eq!(marker_import_count(&output), 0);

    assert_eq!(
        transaction_objects(&output),
        TransactionObjects {
            memories: vec![],
            globals: vec![0, 1],
            functions: vec![0, 1, 2],
            tables: vec![],
        }
    );
    assert!(printed.contains("tglobal.get 0"), "{printed}");
    assert!(printed.contains("tglobal.set 1"), "{printed}");
}

#[test]
fn rewrite_remaps_exports_after_stripping_root_marker_imports() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Unit (struct))
              (type $Bank (struct))
              (import "env" "keep" (func $keep))
              (import "twasm.root.get" "bank"
                (func $get_bank (result (ref null $Bank))))
              (import "twasm.root.set" "bank"
                (func $set_bank (param (ref null $Bank)) (result (ref null $Unit))))
              (func $unit_getter (export "kotlin.Unit_getInstance") (result (ref null $Unit))
                ref.null $Unit)
              (func $publish (export "publish")
                call $keep)
              (func $read_bank (export "readBank") (result (ref null $Bank))
                call $get_bank)
              (func $install_bank (export "installBank")
                    (param $bank (ref null $Bank))
                    (result (ref null $Unit))
                local.get $bank
                call $set_bank))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type_with_fields("Bank", vec![])],
        &[],
        vec![KotlinRoot {
            name: "bank".into(),
            r#type: "Bank".into(),
            nullable: true,
        }],
    );

    let (output, _) = rewrite_kotlin_module(&input, &sidecar).unwrap();

    assert_valid_module(&output);
    assert_eq!(marker_import_count(&output), 0);
    assert_eq!(
        function_exports(&output),
        BTreeMap::from([
            ("installBank".into(), 4),
            ("kotlin.Unit_getInstance".into(), 1),
            ("publish".into(), 2),
            ("readBank".into(), 3),
        ])
    );
}

#[test]
fn rewrite_remaps_start_function_after_stripping_root_marker_imports() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Unit (struct))
              (type $Bank (struct))
              (import "env" "observe" (func $observe (param (ref null $Bank))))
              (import "twasm.root.get" "bank"
                (func $get_bank (result (ref null $Bank))))
              (import "twasm.root.set" "bank"
                (func $set_bank (param (ref null $Bank)) (result (ref null $Unit))))
              (func (export "kotlin.Unit_getInstance") (result (ref null $Unit))
                ref.null $Unit)
              (func $initialize
                call $get_bank
                call $observe
                ref.null $Bank
                call $set_bank
                drop)
              (start $initialize))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type_with_fields("Bank", vec![])],
        &[],
        vec![KotlinRoot {
            name: "bank".into(),
            r#type: "Bank".into(),
            nullable: true,
        }],
    );

    let (output, _) = rewrite_kotlin_module(&input, &sidecar).unwrap();

    assert_valid_module(&output);
    assert_eq!(marker_import_count(&output), 0);
    assert_eq!(start_function(&output), Some(2));
}

#[test]
fn rewrite_remaps_element_function_refs_after_stripping_root_marker_imports() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Bank (struct))
              (import "env" "keep" (func $keep))
              (import "twasm.root.get" "bank"
                (func $get_bank (result (ref null $Bank))))
              (table 3 funcref)
              (func $publish
                call $keep)
              (func $read_bank (result (ref null $Bank))
                call $get_bank)
              (elem (i32.const 0) func $keep $publish))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type_with_fields("Bank", vec![])],
        &[],
        vec![KotlinRoot {
            name: "bank".into(),
            r#type: "Bank".into(),
            nullable: true,
        }],
    );

    let (output, _) = rewrite_kotlin_module(&input, &sidecar).unwrap();

    assert_valid_module(&output);
    assert_eq!(marker_import_count(&output), 0);
    assert_eq!(element_function_indices(&output), vec![vec![0, 1]]);
}

#[test]
fn rewrite_rejects_element_that_mixes_ordinary_and_promoted_functions() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Bank (struct))
              (import "env" "keep" (func $keep))
              (import "twasm.root.get" "bank"
                (func $get_bank (result (ref null $Bank))))
              (table 2 funcref)
              (func $read_bank (result (ref null $Bank))
                call $get_bank)
              (elem (i32.const 0) func $keep $read_bank))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type_with_fields("Bank", vec![])],
        &[],
        vec![KotlinRoot {
            name: "bank".into(),
            r#type: "Bank".into(),
            nullable: true,
        }],
    );

    let error = rewrite_kotlin_module(&input, &sidecar).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("function index element uses the wrong reference namespace"),
        "{error}"
    );
}

#[test]
fn rewrite_rejects_unknown_root_marker_import_name() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Bank (struct))
              (import "twasm.root.get" "missing"
                (func $get_missing (result (ref null $Bank)))))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type_with_fields("Bank", vec![])],
        &[],
        vec![KotlinRoot {
            name: "bank".into(),
            r#type: "Bank".into(),
            nullable: true,
        }],
    );

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(err.contains("names unknown root"), "{err}");
}

#[test]
fn rewrite_rejects_root_marker_import_type_mismatch() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Bank (struct))
              (type $Vault (struct))
              (import "twasm.root.get" "bank"
                (func $get_bank (result (ref null $Vault)))))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type_with_fields("Bank", vec![])],
        &[],
        vec![KotlinRoot {
            name: "bank".into(),
            r#type: "Bank".into(),
            nullable: true,
        }],
    );

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(err.contains("has type index"), "{err}");
}

#[test]
fn rewrite_rejects_root_marker_import_nullability_mismatch() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Bank (struct))
              (import "twasm.root.get" "bank"
                (func $get_bank (result (ref $Bank)))))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type_with_fields("Bank", vec![])],
        &[],
        vec![KotlinRoot {
            name: "bank".into(),
            r#type: "Bank".into(),
            nullable: true,
        }],
    );

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(err.contains("must use nullable concrete root ref"), "{err}");
}

#[test]
fn rewrite_rejects_root_marker_import_exact_ref() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Bank (struct))
              (import "twasm.root.get" "bank"
                (func $get_bank (result (ref (exact $Bank))))))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type_with_fields("Bank", vec![])],
        &[],
        vec![KotlinRoot {
            name: "bank".into(),
            r#type: "Bank".into(),
            nullable: true,
        }],
    );

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(err.contains("must use nullable concrete root ref"), "{err}");
}

#[test]
fn rewrite_rejects_root_marker_import_abstract_ref() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Bank (struct))
              (import "twasm.root.get" "bank"
                (func $get_bank (result (ref null struct)))))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type_with_fields("Bank", vec![])],
        &[],
        vec![KotlinRoot {
            name: "bank".into(),
            r#type: "Bank".into(),
            nullable: true,
        }],
    );

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(err.contains("must use nullable concrete root ref"), "{err}");
}

#[test]
fn rewrite_rejects_root_set_marker_param_type_mismatch() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Unit (struct))
              (type $Bank (struct))
              (type $Vault (struct))
              (import "twasm.root.set" "bank"
                (func $set_bank (param (ref null $Vault)) (result (ref null $Unit))))
              (func (export "kotlin.Unit_getInstance") (result (ref null $Unit))
                ref.null $Unit))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type_with_fields("Bank", vec![])],
        &[],
        vec![KotlinRoot {
            name: "bank".into(),
            r#type: "Bank".into(),
            nullable: true,
        }],
    );

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(err.contains("has type index"), "{err}");
}

#[test]
fn rewrite_rejects_root_set_marker_wrong_result_type() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Unit (struct))
              (type $Bank (struct))
              (import "twasm.root.set" "bank"
                (func $set_bank (param (ref null $Bank)) (result (ref null $Bank))))
              (func (export "kotlin.Unit_getInstance") (result (ref null $Unit))
                ref.null $Unit))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type_with_fields("Bank", vec![])],
        &[],
        vec![KotlinRoot {
            name: "bank".into(),
            r#type: "Bank".into(),
            nullable: true,
        }],
    );

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(
        err.contains("must return kotlin.Unit_getInstance type"),
        "{err}"
    );
}

#[test]
fn rewrite_merges_existing_transaction_object_metadata() {
    let input = wat::parse_str(
        r#"
            (module
              (tglobal $root (mut i32) (i32.const 0))
              (func (export "publish")
                i32.const 1
                tglobal.set $root))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(vec![], &["publish"], vec![]);

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();

    assert_eq!(report.rewritten_tfuncs, 1);
    assert_eq!(
        transaction_objects(&output),
        TransactionObjects {
            memories: vec![],
            globals: vec![0],
            functions: vec![0],
            tables: vec![],
        }
    );
}

#[test]
fn rewrite_merges_existing_transaction_table_metadata() {
    let input = wat::parse_str(
        r#"
            (module
              (ttable $root 1 funcref)
              (func (export "publish")
                ttable.size $root
                drop))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(vec![], &["publish"], vec![]);

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();

    assert_eq!(report.rewritten_tfuncs, 1);
    assert_eq!(
        transaction_objects(&output),
        TransactionObjects {
            memories: vec![],
            globals: vec![],
            functions: vec![0],
            tables: vec![0],
        }
    );
}

#[test]
fn rewrite_lowers_struct_object_ops_in_marked_transaction_function() {
    let input = wat::parse_str(
        r#"
            (module
              (type $account (struct (field (mut i64))))
              (func (export "transfer") (param $account (ref $account)) (param $delta i64) (result i64)
                local.get $account
                struct.get $account 0
                local.get $delta
                i64.add
                local.get $account
                local.get $account
                struct.get $account 0
                local.get $delta
                i64.add
                struct.set $account 0))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(vec![struct_type("Account")], &["transfer"], vec![]);

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();

    assert!(report.rewritten_object_ops > 0, "{report:?}");
    assert_valid_module(&output);
    assert!(printed.contains("tref.cast_read"), "{printed}");
    assert!(printed.contains("tref.cast_write"), "{printed}");
    assert!(printed.contains("tstruct.get"), "{printed}");
    assert!(printed.contains("tstruct.set"), "{printed}");
}

#[test]
fn rewrite_lowers_array_object_ops_in_marked_transaction_function() {
    let input = wat::parse_str(
        r#"
            (module
              (type $accounts (array (mut i32)))
              (func (export "transfer") (param $accounts (ref $accounts)) (result i32)
                local.get $accounts
                i32.const 0
                array.get $accounts
                drop
                local.get $accounts
                i32.const 0
                i32.const 7
                array.set $accounts
                local.get $accounts
                array.len))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(vec![array_type("Accounts")], &["transfer"], vec![]);

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();

    assert!(report.rewritten_object_ops > 0, "{report:?}");
    assert_valid_module(&output);
    assert!(printed.contains("tref.cast_read"), "{printed}");
    assert!(printed.contains("tref.cast_write"), "{printed}");
    assert!(printed.contains("tarray.get"), "{printed}");
    assert!(printed.contains("tarray.set"), "{printed}");
    assert!(printed.contains("tarray.len"), "{printed}");
}

#[test]
fn rewrite_lowers_persistent_constructors_to_native_transaction_ops() {
    let input = wat::parse_str(
        r#"
            (module
              (type $account (struct (field (mut i64))))
              (type $accounts (array (mut i32)))
              (func (export "transfer")
                i64.const 10
                struct.new $account
                drop
                i32.const 7
                i32.const 2
                array.new $accounts
                drop))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type("Account"), array_type("Accounts")],
        &["transfer"],
        vec![],
    );

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();

    assert_eq!(report.rewritten_object_ops, 2, "{report:?}");
    assert_valid_module(&output);
    assert!(printed.contains("tstruct.new"), "{printed}");
    assert!(printed.contains("tarray.new"), "{printed}");
}

#[test]
fn rewrite_accepts_txref_get_into_persistent_field_without_rewriting_constructor() {
    let input = wat::parse_str(
        r#"
        (module
          (type $kotlin.String (struct (field (mut i32))))
          (type $TxRefString (struct (field (mut (ref null $kotlin.String)))))
          (type $Bank (struct (field (mut (ref null $kotlin.String)))))
          (func $"twasm.TxRef.get"
                (param $txref (ref $TxRefString))
                (result (ref null $kotlin.String))
            local.get $txref
            struct.get $TxRefString 0)
          (func (export "publish")
                (param $txref (ref $TxRefString))
                (result (ref null $Bank))
            local.get $txref
            call $"twasm.TxRef.get"
            struct.new $Bank))
        "#,
    )
    .unwrap();
    let mut sidecar = sidecar(
        vec![struct_type_with_fields(
            "Bank",
            vec![nullable_ref_field("note", "kotlin.String")],
        )],
        &["publish"],
        vec![],
    );
    sidecar.gc_wasm.capture = KotlinGcWasmCapture::AllModuleGcTypes;

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();

    assert_valid_module(&output);
    assert_eq!(report.rewritten_object_ops, 2, "{report:?}");
    assert!(printed.contains("tstruct.new"), "{printed}");
}

#[test]
fn rewrite_accepts_txref_get_passed_to_helper_persistent_field() {
    let input = wat::parse_str(
        r#"
        (module
          (type $kotlin.String (struct (field (mut i32))))
          (type $TxRefString (struct (field (mut (ref null $kotlin.String)))))
          (type $Bank (struct (field (mut (ref null $kotlin.String)))))
          (func $"twasm.TxRef.get"
                (param $txref (ref $TxRefString))
                (result (ref null $kotlin.String))
            local.get $txref
            struct.get $TxRefString 0)
          (func $install
                (param $note (ref null $kotlin.String))
                (result (ref null $Bank))
            local.get $note
            struct.new $Bank)
          (func (export "publish")
                (param $txref (ref $TxRefString))
                (result (ref null $Bank))
            local.get $txref
            call $"twasm.TxRef.get"
            call $install))
        "#,
    )
    .unwrap();
    let mut sidecar = sidecar(
        vec![struct_type_with_fields(
            "Bank",
            vec![nullable_ref_field("note", "kotlin.String")],
        )],
        &["publish"],
        vec![],
    );
    sidecar.gc_wasm.capture = KotlinGcWasmCapture::AllModuleGcTypes;

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();

    assert_valid_module(&output);
    assert_eq!(report.rewritten_object_ops, 2, "{report:?}");
    assert!(printed.contains("tcall $install"), "{printed}");
}

#[test]
fn rewrite_implicitly_accepts_ordinary_ref_passed_to_persistent_constructor_field() {
    let input = wat::parse_str(
        r#"
        (module
          (type $kotlin.String (struct (field (mut i32))))
          (type $Bank (struct (field (mut (ref null $kotlin.String)))))
          (global $source (ref null $kotlin.String)
            ref.null $kotlin.String)
          (func $"Bank.<init>"
                (param $this (ref null $Bank))
                (param $note (ref null $kotlin.String))
                (result (ref null $Bank))
            local.get $this
            ref.is_null
            if
              ref.null $kotlin.String
              struct.new $Bank
              local.set $this
            end
            local.get $this
            local.get $note
            struct.set $Bank 0
            local.get $this)
          (func (export "publish") (result (ref null $Bank))
            ref.null none
            global.get $source
            call $"Bank.<init>"))
        "#,
    )
    .unwrap();
    let mut sidecar = sidecar(
        vec![struct_type_with_fields(
            "Bank",
            vec![nullable_ref_field("note", "kotlin.String")],
        )],
        &["publish"],
        vec![],
    );
    sidecar.gc_wasm.capture = KotlinGcWasmCapture::AllModuleGcTypes;

    let (output, _) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    assert_valid_module(&output);
}

#[test]
fn rewrite_implicitly_accepts_constructor_field_read_from_ordinary_param() {
    let input = wat::parse_str(
        r#"
        (module
          (type $kotlin.String (struct (field (mut i32))))
          (type $Wrapper (struct (field (mut (ref null $kotlin.String)))))
          (type $Bank (struct (field (mut (ref null $kotlin.String)))))
          (global $source (ref null $Wrapper)
            ref.null $Wrapper)
          (func $"Bank.<init>"
                (param $this (ref null $Bank))
                (param $wrapper (ref null $Wrapper))
                (result (ref null $Bank))
            local.get $this
            ref.is_null
            if
              ref.null $kotlin.String
              struct.new $Bank
              local.set $this
            end
            local.get $this
            local.get $wrapper
            struct.get $Wrapper 0
            struct.set $Bank 0
            local.get $this)
          (func (export "publish") (result (ref null $Bank))
            ref.null none
            global.get $source
            call $"Bank.<init>"))
        "#,
    )
    .unwrap();
    let mut sidecar = sidecar(
        vec![struct_type_with_fields(
            "Bank",
            vec![nullable_ref_field("note", "kotlin.String")],
        )],
        &["publish"],
        vec![],
    );
    sidecar.gc_wasm.capture = KotlinGcWasmCapture::AllModuleGcTypes;
    sidecar.copyable_types = vec![copyable_struct(
        "Wrapper",
        vec![nullable_ref_field("note", "kotlin.String")],
    )];

    let (output, _) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    assert_valid_module(&output);
}

#[test]
fn rewrite_implicitly_accepts_ordinary_ref_passed_to_helper_persistent_field() {
    let input = wat::parse_str(
        r#"
        (module
          (type $kotlin.String (struct (field (mut i32))))
          (type $Bank (struct (field (mut (ref null $kotlin.String)))))
          (global $source (ref null $kotlin.String)
            ref.null $kotlin.String)
          (func $install
                (param $note (ref null $kotlin.String))
                (result (ref null $Bank))
            local.get $note
            struct.new $Bank)
          (func (export "publish") (result (ref null $Bank))
            global.get $source
            call $install))
        "#,
    )
    .unwrap();
    let mut sidecar = sidecar(
        vec![struct_type_with_fields(
            "Bank",
            vec![nullable_ref_field("note", "kotlin.String")],
        )],
        &["publish"],
        vec![],
    );
    sidecar.gc_wasm.capture = KotlinGcWasmCapture::AllModuleGcTypes;

    let (output, _) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    assert_valid_module(&output);
}

#[test]
fn rewrite_implicitly_accepts_ordinary_ref_tail_called_to_helper_persistent_field() {
    let input = wat::parse_str(
        r#"
        (module
          (type $kotlin.String (struct (field (mut i32))))
          (type $Bank (struct (field (mut (ref null $kotlin.String)))))
          (global $source (ref null $kotlin.String)
            ref.null $kotlin.String)
          (func $install
                (param $note (ref null $kotlin.String))
                (result (ref null $Bank))
            local.get $note
            struct.new $Bank)
          (func (export "publish") (result (ref null $Bank))
            global.get $source
            return_call $install))
        "#,
    )
    .unwrap();
    let mut sidecar = sidecar(
        vec![struct_type_with_fields(
            "Bank",
            vec![nullable_ref_field("note", "kotlin.String")],
        )],
        &["publish"],
        vec![],
    );
    sidecar.gc_wasm.capture = KotlinGcWasmCapture::AllModuleGcTypes;

    let (output, _) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    assert_valid_module(&output);
}

#[test]
fn rewrite_accepts_transaction_local_builtin_copyable_ref_into_persistent_field() {
    let input = wat::parse_str(
        r#"
        (module
          (type $kotlin.String (struct (field (mut i32))))
          (type $Bank (struct (field (mut (ref null $kotlin.String)))))
          (func (export "publish") (result (ref null $Bank))
            i32.const 7
            struct.new $kotlin.String
            struct.new $Bank))
        "#,
    )
    .unwrap();
    let mut sidecar = sidecar(
        vec![struct_type_with_fields(
            "Bank",
            vec![nullable_ref_field("note", "kotlin.String")],
        )],
        &["publish"],
        vec![],
    );
    sidecar.gc_wasm.capture = KotlinGcWasmCapture::AllModuleGcTypes;

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();

    assert_valid_module(&output);
    assert_eq!(report.rewritten_object_ops, 2, "{report:?}");
    assert!(printed.contains("tstruct.new $kotlin.String"), "{printed}");
    assert!(printed.contains("tstruct.new $Bank"), "{printed}");
}

#[test]
fn rewrite_accepts_default_sidecar_builtin_copyable_ref_target() {
    let input = wat::parse_str(
        r#"
        (module
          (type $kotlin.String (struct (field (mut i32))))
          (type $Bank (struct (field (mut (ref null $kotlin.String)))))
          (func (export "publish") (result (ref null $Bank))
            i32.const 7
            struct.new $kotlin.String
            struct.new $Bank))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type_with_fields(
            "Bank",
            vec![nullable_ref_field("note", "kotlin.String")],
        )],
        &["publish"],
        vec![],
    );

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();

    assert_valid_module(&output);
    assert_eq!(report.rewritten_object_ops, 2, "{report:?}");
    assert!(printed.contains("tstruct.new $Bank"), "{printed}");
}

/// Optimized Kotlin inlines field getters into code between transaction
/// blocks, such as reading `TransactionAbortedException.code` in a catch
/// handler. Native field reads are only valid inside a transaction, so the
/// read goes through a generated accessor transaction function.
#[test]
fn rewrite_routes_field_reads_between_transaction_blocks_through_accessors() {
    let input = wat::parse_str(
        r#"
        (module
          (type $Note (struct (field $code (mut i32)) (field $flag (mut i8))))
          (import "twasm.transaction" "begin" (func $begin))
          (import "twasm.transaction" "end_result" (func $end (result i32)))
          (func $run (export "run") (param $note (ref null $Note)) (result i32)
            call $begin
            call $end
            drop
            local.get $note
            struct.get $Note $code
            local.get $note
            struct.get_s $Note $flag
            i32.add))
        "#,
    )
    .unwrap();
    let mut sidecar = sidecar(vec![], &[], vec![]);
    sidecar.gc_wasm.capture = KotlinGcWasmCapture::AllModuleGcTypes;

    let (output, _) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    assert_valid_module(&output);
    let printed = wasmprinter::print_bytes(&output).unwrap();
    let run = printed
        .split("(func ")
        .find(|body| body.starts_with("$run"))
        .expect("rewritten module keeps the run function");
    assert!(!run.contains("tstruct.get"), "{printed}");
}

/// A `MutableList` field compiles to a ref to `kotlin.Any`. Users cannot
/// annotate standard-library types, so a captured one may back a persistent
/// field, unlike the undeclared user type above.
#[test]
fn rewrite_accepts_captured_library_type_in_persistent_field() {
    let input = wat::parse_str(
        r#"
        (module
          (type $kotlin.Any (struct (field (mut i32))))
          (type $Bank (struct (field (mut (ref null $kotlin.Any)))))
          (func (export "publish") (result (ref null $Bank))
            i32.const 7
            struct.new $kotlin.Any
            struct.new $Bank))
        "#,
    )
    .unwrap();
    let mut sidecar = sidecar(
        vec![struct_type_with_fields(
            "Bank",
            vec![nullable_ref_field("items", "kotlin.Any")],
        )],
        &["publish"],
        vec![],
    );
    sidecar.gc_wasm.capture = KotlinGcWasmCapture::AllModuleGcTypes;

    let (output, _) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    assert_valid_module(&output);
}

#[test]
fn rewrite_rejects_transaction_local_noncopyable_ref_into_persistent_field() {
    let input = wat::parse_str(
        r#"
        (module
          (type $Socket (struct (field (mut i32))))
          (type $Bank (struct (field (mut (ref null $Socket)))))
          (func (export "publish") (result (ref null $Bank))
            i32.const 7
            struct.new $Socket
            struct.new $Bank))
        "#,
    )
    .unwrap();
    let mut sidecar = sidecar(
        vec![struct_type_with_fields(
            "Bank",
            vec![nullable_ref_field("socket", "Socket")],
        )],
        &["publish"],
        vec![],
    );
    sidecar.gc_wasm.capture = KotlinGcWasmCapture::AllModuleGcTypes;

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(
        err.contains("points at non-copyable GC type index"),
        "{err}"
    );
}

#[test]
fn rewrite_implicitly_accepts_global_ordinary_ref_into_persistent_field() {
    let input = wat::parse_str(
        r#"
        (module
          (type $kotlin.String (struct (field (mut i32))))
          (type $Bank (struct (field (mut (ref null $kotlin.String)))))
          (global $source (ref null $kotlin.String)
            ref.null $kotlin.String)
          (func (export "publish") (result (ref null $Bank))
            global.get $source
            struct.new $Bank))
        "#,
    )
    .unwrap();
    let mut sidecar = sidecar(
        vec![struct_type_with_fields(
            "Bank",
            vec![nullable_ref_field("note", "kotlin.String")],
        )],
        &["publish"],
        vec![],
    );
    sidecar.gc_wasm.capture = KotlinGcWasmCapture::AllModuleGcTypes;

    let (output, _) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    assert_valid_module(&output);
}

#[test]
fn rewrite_implicitly_accepts_supported_array_elements_and_function_results() {
    let input = wat::parse_str(
        r#"(module
        (type $kotlin.String (struct (field (mut i32))))
        (type $Notes (array (mut (ref null $kotlin.String))))
        (global $source (ref $kotlin.String) (struct.new $kotlin.String (i32.const 7)))
        (func $note (result (ref $kotlin.String)) global.get $source)
        (func (export "publish") (result (ref $Notes))
            (local $notes (ref $Notes))
            call $note i32.const 2 array.new $Notes local.set $notes
            local.get $notes i32.const 0 global.get $source array.set $Notes
            local.get $notes i32.const 0 call $note i32.const 2 array.fill $Notes
            local.get $notes))"#,
    )
    .unwrap();
    let mut metadata = sidecar(
        vec![array_type_with_element(
            "Notes",
            nullable_ref_field("element", "kotlin.String"),
        )],
        &["publish"],
        vec![],
    );
    metadata.gc_wasm.capture = KotlinGcWasmCapture::AllModuleGcTypes;
    let (output, _) = rewrite_kotlin_module(&input, &metadata).unwrap();
    assert_valid_module(&output);
    let text = wasmprinter::print_bytes(&output).unwrap();
    assert!(text.contains("tarray.new"));
    assert!(text.contains("tarray.set"));
    assert!(text.contains("tarray.fill"));
}

#[test]
fn implicit_conversion_rejects_copyable_graphs_with_denied_references() {
    let input = wat::parse_str(
        r#"(module
        (type $kotlin.io.File (struct (field (mut i32))))
        (type $TransferNote (struct (field (mut (ref null $kotlin.io.File)))))
        (type $Bank (struct (field (mut (ref null $TransferNote)))))
        (global $source (ref null $TransferNote) (ref.null $TransferNote))
        (func (export "publish") (result (ref $Bank))
            global.get $source struct.new $Bank))"#,
    )
    .unwrap();
    let mut metadata = sidecar(
        vec![struct_type_with_fields(
            "Bank",
            vec![nullable_ref_field("note", "TransferNote")],
        )],
        &["publish"],
        vec![],
    );
    metadata.gc_wasm.capture = KotlinGcWasmCapture::AllModuleGcTypes;
    metadata.gc_wasm.deny_types = vec!["kotlin.io.File".into()];
    metadata.copyable_types = vec![copyable_struct(
        "TransferNote",
        vec![nullable_ref_field("file", "kotlin.io.File")],
    )];
    let error = rewrite_kotlin_module(&input, &metadata).unwrap_err();
    assert!(format!("{error:#}").contains("references denied type kotlin.io.File"));
}

#[test]
fn rewrite_rejects_uncaptured_gc_containers_of_transactional_references() {
    for container in [
        "(struct (field (mut (ref null $Account))))",
        "(array (mut (ref null $Account)))",
    ] {
        let input = wat::parse_str(format!(
            "(module
            (type $Account (struct (field (mut i64))))
            (type $Holder {container}))"
        ))
        .unwrap();
        let metadata = sidecar(vec![struct_type("Account")], &[], vec![]);
        let error = rewrite_kotlin_module(&input, &metadata).unwrap_err();
        assert!(
            format!("{error:#}").contains("capture the containing type too"),
            "{error:#}"
        );
        let mut captured = metadata;
        captured.gc_wasm.capture = KotlinGcWasmCapture::AllModuleGcTypes;
        let (output, _) = rewrite_kotlin_module(&input, &captured).unwrap();
        assert_valid_module(&output);
    }
}

#[test]
fn rewrite_accepts_explicitly_copyable_container_of_transactional_references() {
    let input = wat::parse_str(
        r#"(module
        (type $Account (struct (field (mut i64))))
        (type $Holder (struct (field (mut (ref null $Account))))))"#,
    )
    .unwrap();
    let mut metadata = sidecar(vec![struct_type("Account")], &[], vec![]);
    metadata.copyable_types = vec![copyable_struct(
        "Holder",
        vec![nullable_ref_field("account", "Account")],
    )];
    let (output, _) = rewrite_kotlin_module(&input, &metadata).unwrap();
    assert_valid_module(&output);
    let printed = wasmprinter::print_bytes(&output).unwrap();
    assert_eq!(printed.matches("(tstruct").count(), 2, "{printed}");
}

#[test]
fn rewrite_implicitly_accepts_branch_local_that_may_hold_ordinary_ref() {
    let input = wat::parse_str(
        r#"
        (module
          (type $kotlin.String (struct (field (mut i32))))
          (type $TxRefString (struct (field (mut (ref null $kotlin.String)))))
          (type $Bank (struct (field (mut (ref null $kotlin.String)))))
          (global $source (ref null $kotlin.String)
            ref.null $kotlin.String)
          (func $"twasm.TxRef.get"
                (param $txref (ref $TxRefString))
                (result (ref null $kotlin.String))
            local.get $txref
            struct.get $TxRefString 0)
          (func (export "publish")
                (param $txref (ref $TxRefString))
                (param $use_global i32)
                (result (ref null $Bank))
            (local $note (ref null $kotlin.String))
            local.get $use_global
            if
              global.get $source
              local.set $note
            else
              local.get $txref
              call $"twasm.TxRef.get"
              local.set $note
            end
            local.get $note
            struct.new $Bank))
        "#,
    )
    .unwrap();
    let mut sidecar = sidecar(
        vec![struct_type_with_fields(
            "Bank",
            vec![nullable_ref_field("note", "kotlin.String")],
        )],
        &["publish"],
        vec![],
    );
    sidecar.gc_wasm.capture = KotlinGcWasmCapture::AllModuleGcTypes;

    let (output, _) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    assert_valid_module(&output);
}

#[test]
fn rewrite_accepts_copyable_txref_get_into_persistent_field_without_rewriting_constructor() {
    let input = wat::parse_str(
        r#"
        (module
          (type $kotlin.String (struct (field (mut i32))))
          (type $Account (struct (field (mut i64))))
          (type $TransferNote
            (struct
              (field (mut (ref null $kotlin.String)))
              (field (mut (ref null $Account)))))
          (type $Bank (struct (field (mut (ref null $TransferNote)))))
          (type $TxRefTransferNote (struct (field (mut (ref null $TransferNote)))))
          (func $"twasm.TxRef.get"
                (param $txref (ref $TxRefTransferNote))
                (result (ref null $TransferNote))
            local.get $txref
            struct.get $TxRefTransferNote 0)
          (func (export "publish")
                (param $txref (ref $TxRefTransferNote))
                (result (ref null $Bank))
            local.get $txref
            call $"twasm.TxRef.get"
            struct.new $Bank))
        "#,
    )
    .unwrap();
    let mut sidecar = sidecar(
        vec![
            struct_type("Account"),
            struct_type_with_fields("Bank", vec![nullable_ref_field("note", "TransferNote")]),
        ],
        &["publish"],
        vec![],
    );
    sidecar.gc_wasm.capture = KotlinGcWasmCapture::AllModuleGcTypes;
    sidecar.copyable_types = vec![copyable_struct(
        "TransferNote",
        vec![
            nullable_ref_field("text", "kotlin.String"),
            nullable_ref_field("source", "Account"),
        ],
    )];

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();

    assert_valid_module(&output);
    assert_eq!(report.rewritten_object_ops, 2, "{report:?}");
    assert!(printed.contains("tstruct.new"), "{printed}");
}

#[test]
fn rewrite_accepts_copyable_field_read_from_txref_get_into_persistent_field() {
    let input = wat::parse_str(
        r#"
        (module
          (type $kotlin.String (struct (field (mut i32))))
          (type $TransferNote (struct (field (mut (ref null $kotlin.String)))))
          (type $Bank (struct (field (mut (ref null $kotlin.String)))))
          (type $TxRefTransferNote (struct (field (mut (ref null $TransferNote)))))
          (func $"twasm.TxRef.get"
                (param $txref (ref $TxRefTransferNote))
                (result (ref null $TransferNote))
            local.get $txref
            struct.get $TxRefTransferNote 0)
          (func (export "publish")
                (param $txref (ref $TxRefTransferNote))
                (result (ref null $Bank))
            local.get $txref
            call $"twasm.TxRef.get"
            struct.get $TransferNote 0
            struct.new $Bank))
        "#,
    )
    .unwrap();
    let mut sidecar = sidecar(
        vec![struct_type_with_fields(
            "Bank",
            vec![nullable_ref_field("note", "kotlin.String")],
        )],
        &["publish"],
        vec![],
    );
    sidecar.gc_wasm.capture = KotlinGcWasmCapture::AllModuleGcTypes;
    sidecar.copyable_types = vec![copyable_struct(
        "TransferNote",
        vec![nullable_ref_field("memo", "kotlin.String")],
    )];

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();

    assert_valid_module(&output);
    assert_eq!(report.rewritten_object_ops, 3, "{report:?}");
    assert!(printed.contains("tstruct.get $TransferNote 0"), "{printed}");
}

#[test]
fn rewrite_rejects_copyable_type_with_denied_field_type() {
    let input = wat::parse_str(
        r#"
        (module
          (type $kotlin.io.File (struct (field (mut i32))))
          (type $TransferNote (struct (field (mut (ref null $kotlin.io.File)))))
          (type $Bank (struct (field (mut (ref null $TransferNote)))))
          (type $TxRefTransferNote (struct (field (mut (ref null $TransferNote)))))
          (func $"twasm.TxRef.get"
                (param $txref (ref $TxRefTransferNote))
                (result (ref null $TransferNote))
            local.get $txref
            struct.get $TxRefTransferNote 0)
          (func (export "publish")
                (param $txref (ref $TxRefTransferNote))
                (result (ref null $Bank))
            local.get $txref
            call $"twasm.TxRef.get"
            struct.new $Bank))
        "#,
    )
    .unwrap();
    let mut sidecar = sidecar(
        vec![struct_type_with_fields(
            "Bank",
            vec![nullable_ref_field("note", "TransferNote")],
        )],
        &["publish"],
        vec![],
    );
    sidecar.gc_wasm.capture = KotlinGcWasmCapture::AllModuleGcTypes;
    sidecar.gc_wasm.deny_types = vec!["kotlin.io.File".into()];
    sidecar.copyable_types = vec![copyable_struct(
        "TransferNote",
        vec![nullable_ref_field("file", "kotlin.io.File")],
    )];

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(
        err.contains("copyable type TransferNote field file references denied type kotlin.io.File"),
        "{err}"
    );
}

#[test]
fn rewrite_rejects_copyable_type_with_omitted_runtime_field() {
    let input = wat::parse_str(
        r#"
        (module
          (type $kotlin.String (struct (field (mut i32))))
          (type $kotlin.io.File (struct (field (mut i32))))
          (type $TransferNote
            (struct
              (field (mut (ref null $kotlin.String)))
              (field (mut (ref null $kotlin.io.File)))))
          (type $Bank (struct (field (mut (ref null $TransferNote)))))
          (func (export "publish")
                (param $note (ref null $TransferNote))
                (result (ref null $Bank))
            local.get $note
            struct.new $Bank))
        "#,
    )
    .unwrap();
    let mut sidecar = sidecar(
        vec![struct_type_with_fields(
            "Bank",
            vec![nullable_ref_field("note", "TransferNote")],
        )],
        &["publish"],
        vec![],
    );
    sidecar.gc_wasm.capture = KotlinGcWasmCapture::AllModuleGcTypes;
    sidecar.gc_wasm.deny_types = vec!["kotlin.io.File".into()];
    sidecar.copyable_types = vec![copyable_struct(
        "TransferNote",
        vec![nullable_ref_field("memo", "kotlin.String")],
    )];

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(
        err.contains("field count mismatch") || err.contains("missing persistent field"),
        "{err}"
    );
}

#[test]
fn rewrite_maps_persistent_gc_types_by_name_section_before_ordinal() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Runtime (struct (field (mut i32))))
              (type $Account (struct (field (mut i64))))
              (func $transfer (export "transfer") (param $account (ref $Account)) (result i64)
                local.get $account
                struct.get $Account 0))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(vec![struct_type("Account")], &["transfer"], vec![]);

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();

    assert_eq!(report.rewritten_tfuncs, 1);
    assert_eq!(report.rewritten_object_ops, 1, "{report:?}");
    assert_valid_module(&output);
    assert!(printed.contains("tstruct.get"), "{printed}");
}

#[test]
fn rewrite_validates_named_persistent_fields_after_runtime_prefix() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Account
                (struct
                  (field $vtable (mut i32))
                  (field $itable (mut i32))
                  (field $rtti (mut i32))
                  (field $_hashCode (mut i32))
                  (field $balance (mut i64))))
              (func $transfer (export "transfer") (param $account (ref $Account)) (result i64)
                local.get $account
                struct.get $Account 4))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(vec![struct_type("Account")], &["transfer"], vec![]);

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();

    assert_eq!(report.rewritten_tfuncs, 1);
    assert_eq!(report.rewritten_object_ops, 1, "{report:?}");
    assert_valid_module(&output);
    assert!(printed.contains("tstruct.get"), "{printed}");
}

#[test]
fn rewrite_rejects_named_struct_sidecar_missing_persistent_field() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Account
                (struct
                  (field $vtable (mut i32))
                  (field $itable (mut i32))
                  (field $rtti (mut i32))
                  (field $_hashCode (mut i32))
                  (field $balance (mut i64))
                  (field $status (mut i32))))
              (func $transfer (export "transfer") (param $account (ref $Account)) (result i64)
                local.get $account
                struct.get $Account 4))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(vec![struct_type("Account")], &["transfer"], vec![]);

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(
        err.contains("missing persistent field status"),
        "unexpected error: {err}"
    );
}

#[test]
fn rewrite_rejects_partial_named_struct_fields_with_unnamed_persistent_field() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Account
                (struct
                  (field $vtable (mut i32))
                  (field $itable (mut i32))
                  (field $rtti (mut i32))
                  (field $_hashCode (mut i32))
                  (field $balance (mut i64))
                  (field (mut i32))))
              (func $transfer (export "transfer") (param $account (ref $Account)) (result i64)
                local.get $account
                struct.get $Account 4))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(vec![struct_type("Account")], &["transfer"], vec![]);

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(
        err.contains("has unnamed non-runtime WasmGC fields"),
        "unexpected error: {err}"
    );
}

#[test]
fn rewrite_lowers_persistent_accessor_bodies_as_native_tfuncs() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Account (struct (field $balance (mut i64))))
              (func $get (param $account (ref $Account)) (result i64)
                local.get $account
                struct.get $Account 0)
              (export "Account.<get-balance>" (func $get))
              (func $transfer (export "transfer") (param $account (ref $Account)) (result i64)
                local.get $account
                call $get))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(vec![struct_type("Account")], &["transfer"], vec![]);

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();
    let objects = transaction_objects(&output);

    assert_eq!(report.rewritten_tfuncs, 1);
    assert_eq!(report.rewritten_object_ops, 1, "{report:?}");
    assert_eq!(objects.functions, vec![0, 1]);
    assert_valid_module(&output);
    assert!(printed.contains("tstruct.get"), "{printed}");
}

#[test]
fn rewrite_rejects_ambiguous_persistent_accessor_name_matches() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Account (struct (field $balance (mut i64))))
              (func $Account.<get-balance> (param $account (ref $Account)) (result i64)
                local.get $account
                struct.get $Account 0)
              (func $other_get (param $account (ref $Account)) (result i64)
                local.get $account
                struct.get $Account 0)
              (export "Account.<get-balance>" (func $other_get))
              (func $transfer (export "transfer") (param $account (ref $Account)) (result i64)
                local.get $account
                call $Account.<get-balance>))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(vec![struct_type("Account")], &["transfer"], vec![]);

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(
        err.contains("ambiguous Kotlin rewrite persistent accessor Account.<get-balance>"),
        "unexpected error: {err}"
    );
}

#[test]
fn rewrite_falls_back_to_next_unmatched_gc_type_after_named_type_mapping() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Runtime (struct (field (mut i32))))
              (type $Account (struct (field (mut i64))))
              (type (struct (field (mut (ref null $Account)))))
              (func $transfer (export "transfer") (param $bank (ref 2)) (result i64)
                local.get $bank
                struct.get 2 0
                ref.as_non_null
                struct.get $Account 0))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![
            struct_type("Account"),
            struct_type_with_fields("Bank", vec![ref_field("account", "Account", true)]),
        ],
        &["transfer"],
        vec![],
    );

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();

    assert_eq!(report.rewritten_tfuncs, 1);
    assert_eq!(report.rewritten_object_ops, 2, "{report:?}");
    assert_valid_module(&output);
    assert!(printed.contains("tstruct.get $Account 0"), "{printed}");
    assert!(printed.contains("tstruct.get 2 0"), "{printed}");
}

#[test]
fn rewrite_rejects_duplicate_sidecar_type_index_mapping() {
    let input = wat::parse_str(
        r#"
            (module
              (type $Account (struct (field (mut i64))))
              (func (export "transfer")))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type("Account"), struct_type("Bank")],
        &["transfer"],
        vec![],
    );

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(
        err.contains("persistent type Bank could not be mapped"),
        "unexpected error: {err}"
    );
}

#[test]
fn rewrite_rejects_sidecar_struct_field_count_mismatch() {
    let input = wat::parse_str(
        r#"
            (module
              (type $account (struct (field (mut i64))))
              (func (export "transfer")))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type_with_fields(
            "Account",
            vec![
                scalar_field("balance", KotlinFieldKind::I64),
                scalar_field("status", KotlinFieldKind::I32),
            ],
        )],
        &["transfer"],
        vec![],
    );

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(err.contains("field count mismatch"), "{err}");
}

#[test]
fn rewrite_rejects_sidecar_struct_field_type_mismatch() {
    let input = wat::parse_str(
        r#"
            (module
              (type $account (struct (field (mut i32))))
              (func (export "transfer")))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(vec![struct_type("Account")], &["transfer"], vec![]);

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(err.contains("field balance type mismatch"), "{err}");
}

#[test]
fn rewrite_rejects_sidecar_packed_struct_field_as_i32() {
    let input = wat::parse_str(
        r#"
            (module
              (type $account (struct (field (mut i8))))
              (func (export "transfer")))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type_with_fields(
            "Account",
            vec![scalar_field("balance", KotlinFieldKind::I32)],
        )],
        &["transfer"],
        vec![],
    );

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(err.contains("expected i32, found i8"), "{err}");
}

#[test]
fn rewrite_rejects_missing_sidecar_layout_metadata() {
    let input = wat::parse_str(
        r#"
            (module
              (type $account (struct (field (mut i64))))
              (func (export "transfer")))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type("Account"), struct_type("Missing")],
        &["transfer"],
        vec![],
    );

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(
        err.contains("persistent type Missing could not be mapped"),
        "{err}"
    );
}

#[test]
fn rewrite_rejects_persistent_ref_to_non_persistent_gc_type() {
    let input = wat::parse_str(
        r#"
            (module
              (type $holder (struct (field (mut (ref null $ordinary)))))
              (type $ordinary (struct (field (mut i64))))
              (func (export "transfer")))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![struct_type_with_fields(
            "Holder",
            vec![ref_field("child", "Holder", true)],
        )],
        &["transfer"],
        vec![],
    );

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(err.contains("points at non-copyable GC type"), "{err}");
}

#[test]
fn rewrite_rejects_sidecar_array_element_type_mismatch() {
    let input = wat::parse_str(
        r#"
            (module
              (type $accounts (array (mut i64)))
              (func (export "transfer")))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(vec![array_type("Accounts")], &["transfer"], vec![]);

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(
        err.contains("persistent type Accounts element type mismatch"),
        "{err}"
    );
}

#[test]
fn rewrite_rejects_sidecar_ref_nullability_mismatch() {
    let input = wat::parse_str(
        r#"
            (module
              (type $account (struct (field (mut i64))))
              (type $holder (struct (field (mut (ref null $account)))))
              (func (export "transfer")))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![
            struct_type("Account"),
            struct_type_with_fields("Holder", vec![ref_field("child", "Account", false)]),
        ],
        &["transfer"],
        vec![],
    );

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(err.contains("nullability mismatch"), "{err}");
}

#[test]
fn rewrite_rejects_sidecar_ref_target_mismatch() {
    let input = wat::parse_str(
        r#"
            (module
              (type $account (struct (field (mut i64))))
              (type $profile (struct (field (mut i64))))
              (type $holder (struct (field (mut (ref null $profile)))))
              (func (export "transfer")))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(
        vec![
            struct_type("Account"),
            struct_type_with_fields("Profile", vec![scalar_field("id", KotlinFieldKind::I64)]),
            struct_type_with_fields("Holder", vec![ref_field("child", "Account", true)]),
        ],
        &["transfer"],
        vec![],
    );

    let err = rewrite_kotlin_module(&input, &sidecar)
        .unwrap_err()
        .to_string();

    assert!(err.contains("expected ref to Account"), "{err}");
}

#[test]
fn rewrite_keeps_array_len_for_unmapped_array_type() {
    let input = wat::parse_str(
        r#"
            (module
              (type $persistent (array (mut i32)))
              (type $ordinary (array (mut i32)))
              (func (export "transfer") (param $ordinary (ref $ordinary)) (result i32)
                local.get $ordinary
                array.len))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(vec![array_type("Persistent")], &["transfer"], vec![]);

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();

    assert_eq!(report.rewritten_object_ops, 1, "{report:?}");
    assert!(printed.contains("tarray.len"), "{printed}");
}

#[test]
fn rewrite_keeps_array_len_after_persistent_array_set_stack_consumption() {
    let input = wat::parse_str(
        r#"
            (module
              (type $persistent (array (mut i32)))
              (type $ordinary (array (mut i32)))
              (func (export "transfer")
                    (param $persistent (ref $persistent))
                    (param $ordinary (ref $ordinary))
                    (result i32)
                local.get $persistent
                i32.const 0
                i32.const 7
                array.set $persistent
                local.get $ordinary
                array.len))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(vec![array_type("Persistent")], &["transfer"], vec![]);

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();

    assert_eq!(report.rewritten_object_ops, 2, "{report:?}");
    assert!(printed.contains("tarray.set"), "{printed}");
    assert!(printed.contains("tarray.len"), "{printed}");
}

#[test]
fn rewrite_does_not_use_stale_stack_types_after_call() {
    let input = wat::parse_str(
        r#"
            (module
              (type $persistent (array (mut i32)))
              (type $ordinary (array (mut i32)))
              (type $make_ty (func (param (ref $persistent)) (result (ref $ordinary))))
              (import "fixture" "make_ordinary" (func $make_ordinary (type $make_ty)))
              (func (export "transfer") (param $persistent (ref $persistent)) (result i32)
                local.get $persistent
                call $make_ordinary
                array.len))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(vec![array_type("Persistent")], &["transfer"], vec![]);

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();

    assert_eq!(report.rewritten_object_ops, 1, "{report:?}");
    assert_valid_module(&output);
    assert!(printed.contains("tarray.len"), "{printed}");
}

#[test]
fn rewrite_preserves_array_len_result_on_type_stack() {
    let input = wat::parse_str(
        r#"
            (module
              (type $persistent (array (mut i32)))
              (type $ordinary (array (mut i32)))
              (func (export "transfer")
                    (param $persistent (ref $persistent))
                    (param $ordinary (ref $ordinary))
                    (result i32)
                local.get $persistent
                local.get $ordinary
                array.len
                drop
                array.len))
        "#,
    )
    .unwrap();
    let sidecar = sidecar(vec![array_type("Persistent")], &["transfer"], vec![]);

    let (output, report) = rewrite_kotlin_module(&input, &sidecar).unwrap();
    let printed = wasmprinter::print_bytes(&output).unwrap();

    assert_eq!(report.rewritten_object_ops, 2, "{report:?}");
    assert!(printed.contains("tarray.len"), "{printed}");
}

#[test]
fn rewrite_preserves_reference_arguments_across_scalar_expressions() {
    for expression in [
        "i32.const 1 nop i32.const 2 i32.add",
        "i32.const 7 i32.const 3 i32.and",
        "i32.const 1 i32.const 2 i32.lt_s",
        "i64.const 5 i64.const 2 i64.or i32.wrap_i64",
        "i64.const 7 i64.popcnt i32.wrap_i64",
        "f64.const 1 f64.const 2 f64.add i32.trunc_f64_s",
        "f32.const 1 f32.neg i32.reinterpret_f32",
        "i32.const 255 i32.extend8_s",
    ] {
        let input = wat::parse_str(format!(
            "(module
              (type $Account (struct (field (mut i64))))
              (type $Box (struct (field (mut (ref null $Account)))))
              (func $sink (param (ref $Box) i32 (ref null $Account))
                local.get 0 local.get 2 struct.set $Box 0)
              (func (export \"transfer\") (param (ref $Box) (ref null $Account))
                local.get 0 {expression} local.get 1 call $sink))"
        ))
        .unwrap();
        let metadata = sidecar(
            vec![
                struct_type("Account"),
                struct_type_with_fields("Box", vec![nullable_ref_field("account", "Account")]),
            ],
            &["transfer", "sink"],
            vec![],
        );
        let (output, _) = rewrite_kotlin_module(&input, &metadata).unwrap();
        assert_valid_module(&output);
    }
}

#[test]
fn rewrite_preserves_pending_arguments_across_reference_calls() {
    let input = wat::parse_str(
        r#"(module
      (type $Account (struct (field (mut i64))))
      (type $Box (struct (field (mut (ref null $Account)))))
      (type $callback (func (param (ref null $Account)) (result (ref null $Account))))
      (func $sink (param (ref $Box) i32 (ref null $Account))
        local.get 0 local.get 2 struct.set $Box 0)
      (func (export "transfer") (param (ref $Box) (ref null $Account) (ref $callback))
        local.get 0 i32.const 0 local.get 1 local.get 2 call_ref $callback call $sink))"#,
    )
    .unwrap();
    let mut metadata = sidecar(
        vec![
            struct_type("Account"),
            struct_type_with_fields("Box", vec![nullable_ref_field("account", "Account")]),
        ],
        &["transfer", "sink"],
        vec![],
    );
    metadata.gc_wasm.capture = KotlinGcWasmCapture::AllModuleGcTypes;
    let (output, _) = rewrite_kotlin_module(&input, &metadata).unwrap();
    assert_valid_module(&output);
    assert!(
        wasmprinter::print_bytes(&output)
            .unwrap()
            .contains("tcall_ref")
    );
}

fn transaction_objects(bytes: &[u8]) -> TransactionObjects {
    let mut transaction_types = Vec::new();
    let mut function_types = Vec::new();
    let mut objects = TransactionObjects::default();
    for payload in Parser::new(0).parse_all(bytes) {
        let payload = payload.expect("payload");
        match payload {
            Payload::TypeSection(section) => {
                for group in section {
                    for ty in group.expect("type group").into_types() {
                        transaction_types.push(matches!(
                            ty.composite_type.inner,
                            CompositeInnerType::Func(ref func) if func.transaction()
                        ));
                    }
                }
            }
            Payload::ImportSection(section) => {
                for import in section.into_imports() {
                    match import.expect("import").ty {
                        TypeRef::Func(index) | TypeRef::FuncExact(index) => {
                            function_types.push(index)
                        }
                        TypeRef::TMemory(_) => objects.memories.push(objects.memories.len() as u32),
                        TypeRef::TGlobal(_) => objects.globals.push(objects.globals.len() as u32),
                        TypeRef::TTable(_) => objects.tables.push(objects.tables.len() as u32),
                        _ => {}
                    }
                }
            }
            Payload::FunctionSection(section) => {
                function_types.extend(section.into_iter().map(|ty| ty.expect("function type")));
            }
            Payload::MemorySection(section) => {
                for memory in section {
                    if memory.expect("memory").namespace == EntityNamespace::Transactional {
                        objects.memories.push(objects.memories.len() as u32);
                    }
                }
            }
            Payload::GlobalSection(section) => {
                for global in section {
                    if global.expect("global").ty.namespace == EntityNamespace::Transactional {
                        objects.globals.push(objects.globals.len() as u32);
                    }
                }
            }
            Payload::TableSection(section) => {
                for table in section {
                    if table.expect("table").ty.namespace == EntityNamespace::Transactional {
                        objects.tables.push(objects.tables.len() as u32);
                    }
                }
            }
            Payload::CustomSection(section) => {
                assert_ne!(section.name(), TRANSACTION_OBJECTS_CUSTOM_SECTION);
            }
            _ => {}
        }
    }
    objects.functions = function_types
        .into_iter()
        .enumerate()
        .filter_map(|(function, ty)| {
            transaction_types
                .get(ty as usize)
                .copied()
                .unwrap_or(false)
                .then_some(function as u32)
        })
        .collect();
    objects
}

fn assert_valid_module(bytes: &[u8]) {
    Validator::new()
        .validate_all(bytes)
        .expect("rewritten module should validate");
}

fn marker_import_count(bytes: &[u8]) -> usize {
    let mut count = 0;
    for payload in Parser::new(0).parse_all(bytes) {
        let payload = payload.expect("payload");
        let Payload::ImportSection(section) = payload else {
            continue;
        };
        for import in section.into_imports() {
            let import = import.expect("import");
            if matches!(import.module, "twasm.root.get" | "twasm.root.set") {
                count += 1;
            }
        }
    }
    count
}

fn function_exports(bytes: &[u8]) -> BTreeMap<String, u32> {
    let mut exports = BTreeMap::new();
    for payload in Parser::new(0).parse_all(bytes) {
        let payload = payload.expect("payload");
        let Payload::ExportSection(section) = payload else {
            continue;
        };
        for export in section {
            let export = export.expect("export");
            if matches!(export.kind, ExternalKind::Func | ExternalKind::FuncExact) {
                exports.insert(export.name.to_string(), export.index);
            }
        }
    }
    exports
}

fn start_function(bytes: &[u8]) -> Option<u32> {
    for payload in Parser::new(0).parse_all(bytes) {
        let payload = payload.expect("payload");
        if let Payload::StartSection { func, .. } = payload {
            return Some(func);
        }
    }
    None
}

fn element_function_indices(bytes: &[u8]) -> Vec<Vec<u32>> {
    let mut segments = Vec::new();
    for payload in Parser::new(0).parse_all(bytes) {
        let payload = payload.expect("payload");
        let Payload::ElementSection(section) = payload else {
            continue;
        };
        for segment in section {
            let segment = segment.expect("element segment");
            let funcs = match segment.items {
                ElementItems::Functions(funcs) => funcs,
                ElementItems::Expressions(_, _) => panic!("expected function element items"),
            };
            let mut indices = Vec::new();
            for func in funcs {
                indices.push(func.expect("function index"));
            }
            segments.push(indices);
        }
    }
    segments
}
