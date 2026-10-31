use twasm_kotlin::kotlin::{reference, reference_host};

fn adapt(source: &str) -> Vec<u8> {
    reference::adapt_module(&wat::parse_str(source).unwrap()).unwrap()
}

#[test]
fn malformed_input_returns_an_error() {
    assert!(reference::adapt_module(b"not wasm").is_err());
    assert!(reference_host::script(b"not wasm", "", &[1]).is_err());
}

#[test]
fn exported_ordinary_entrypoints_are_not_silently_made_atomic() {
    let input = wat::parse_str("(module (func (export \"run\")))").unwrap();
    let error = reference::adapt_module(&input).unwrap_err().to_string();
    assert!(error.contains("must be declared @TxnFunc"), "{error}");
}

#[test]
fn persistent_globals_are_never_downgraded() {
    let input = wat::parse_str("(module (pglobal (mut i32) (i32.const 1)))").unwrap();
    assert!(
        reference::adapt_module(&input)
            .unwrap_err()
            .to_string()
            .contains("no pglobal")
    );
}

#[test]
fn mixed_global_namespaces_are_remapped_and_status_wrappers_are_ordinary() {
    let output = adapt(
        r#"(module
      (global $ordinary (export "ordinary") (mut i32) (i32.const 10))
      (tglobal $transactional (export "transactional") (mut i32) (i32.const 20))
      (global $last (mut i32) (i32.const 30))
      (tfunc (export "sum") (result i32)
        (i32.add (global.get $ordinary)
          (i32.add (tglobal.get $transactional) (global.get $last)))))"#,
    );
    let printed = wasmprinter::print_bytes(&output).unwrap();
    assert!(printed.contains("tglobal.get $last"), "{printed}");
    assert!(printed.contains("__twasm_try_sum"));
    assert!(printed.contains("ttry (result i32)"));
    let mut flags = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(&output) {
        if let wasmparser::Payload::TypeSection(section) = payload.unwrap() {
            for group in section {
                for subtype in group.unwrap().into_types() {
                    if let wasmparser::CompositeInnerType::Func(function) =
                        subtype.composite_type.inner
                    {
                        flags.push(function.transaction());
                    }
                }
            }
        }
    }
    assert_eq!(flags, [true, false]);
}

#[test]
fn start_is_deferred_until_transactional_initialization() {
    let output = adapt(
        r#"(module
      (global $value (mut i32) (i32.const 0))
      (func $initialize (global.set $value (i32.const 42)))
      (start $initialize)
      (tfunc (export "read") (result i32) (global.get $value)))"#,
    );
    for payload in wasmparser::Parser::new(0).parse_all(&output) {
        assert!(!matches!(
            payload.unwrap(),
            wasmparser::Payload::StartSection { .. }
        ));
    }
    let (_, script) = reference_host::script(&output, "(tinvoke $program \"read\")", &[1]).unwrap();
    assert!(
        script
            .find("(tinvoke $program \"__twasm_initialize\")")
            .unwrap()
            < script.find("(tinvoke $program \"read\")").unwrap()
    );
}

#[test]
fn reserved_exports_and_imported_state_are_rejected() {
    for source in [
        "(module (tfunc (export \"__twasm_try_run\")))",
        "(module (tfunc (export \"__twasm_initialize\")))",
        "(module (import \"host\" \"memory\" (memory 1)))",
        "(module (import \"host\" \"value\" (global i32)))",
        "(module (table 1 funcref))",
    ] {
        let input = wat::parse_str(source).unwrap();
        assert!(reference::adapt_module(&input).is_err(), "{source}");
    }
}

#[test]
fn ordinary_externref_null_tests_stay_ordinary() {
    let output = adapt(
        r#"(module (tfunc (export "isNull")
      (param externref) (result i32) (ref.is_null (local.get 0))))"#,
    );
    let printed = wasmprinter::print_bytes(output).unwrap();
    assert!(printed.contains("ref.is_null"));
    assert!(!printed.contains("tref.is_null"));
}

#[test]
fn converted_function_reference_null_tests_are_transactional() {
    let output = adapt(
        r#"(module (tfunc (export "isNull")
      (param funcref) (result i32) (ref.is_null (local.get 0))))"#,
    );
    assert!(
        wasmprinter::print_bytes(output)
            .unwrap()
            .contains("tref.is_null")
    );
    let output = adapt(
        r#"(module (tfunc (export "isNull")
      (result i32) (ref.is_null (ref.null func))))"#,
    );
    assert!(
        wasmprinter::print_bytes(output)
            .unwrap()
            .contains("tref.null")
    );
}

#[test]
fn random_host_import_contract_and_pool_limits_are_checked() {
    for source in [
        "(module (import \"twasm.reference.host\" \"random_get\" (func)))",
        "(module (import \"twasm.reference.host\" \"memory\" (tmemory 0)))",
        "(module (import \"twasm.reference.host\" \"unknown\" (func)))",
    ] {
        assert!(reference_host::requirement(&wat::parse_str(source).unwrap()).is_err());
    }
    let memory = wasmparser::MemoryType {
        memory64: false,
        shared: false,
        initial: 0,
        maximum: Some(1),
        page_size_log2: None,
        namespace: wasmparser::EntityNamespace::Transactional,
    };
    assert!(reference_host::provider(memory, &[]).is_err());
    assert!(reference_host::provider(memory, &vec![0; 16 * 1024 * 1024 + 1]).is_err());
    assert!(reference_host::provider(memory, &[1, 2, 3, 4]).is_ok());
}

#[test]
fn scalar_scratch_operations_and_data_are_transactional() {
    let output = adapt(
        r#"(module
      (memory 0 1)
      (data $bytes "abcd")
      (tfunc (export "run") (result i32)
        (drop (memory.grow (i32.const 1)))
        (memory.init $bytes (i32.const 0) (i32.const 0) (i32.const 4))
        (data.drop $bytes)
        (i32.load (i32.const 0))))"#,
    );
    let printed = wasmprinter::print_bytes(output).unwrap();
    for expected in ["tmemory.grow", "tmemory.init", "tdata.drop", "i32.tload"] {
        assert!(printed.contains(expected), "{expected}: {printed}");
    }
}

#[test]
fn cloned_array_data_indices_follow_the_merged_namespace() {
    let source = wat::parse_str(
        r#"(module
      (type $bytes (array (mut i8)))
      (data "abc")
      (func $run (export "run") (result (ref $bytes))
        (array.new_data $bytes 0 (i32.const 0) (i32.const 3))))"#,
    )
    .unwrap();
    let metadata = twasm_kotlin::kotlin_metadata::parse_kotlin_sidecar(
        br#"{
      "version":1, "module":"data-remap",
      "gcWasm":{"capture":"allModuleGcTypes","denyTypes":[]},
      "persistentTypes":[],"transactionFunctions":["run"],"roots":[]
    }"#
        .as_slice(),
    )
    .unwrap();
    let (source, _) = twasm_kotlin::rewrite_kotlin_module(&source, &metadata).unwrap();
    let output = reference::adapt_module(&source).unwrap();
    let mut indices = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(&output) {
        if let wasmparser::Payload::CodeSectionEntry(body) = payload.unwrap() {
            for operator in body.get_operators_reader().unwrap() {
                if let wasmparser::Operator::TArrayNewData {
                    array_data_index, ..
                } = operator.unwrap()
                {
                    indices.push(array_data_index);
                }
            }
        }
    }
    assert_eq!(indices, [1]);
}
