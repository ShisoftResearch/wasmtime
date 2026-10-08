use wasmtime_transaction_tools::kotlin_metadata::{
    KotlinCopyableSource, KotlinFieldKind, KotlinGcWasmCapture, KotlinPersistentKind,
    parse_kotlin_sidecar,
};

#[test]
fn annotated_global_metadata_rejects_invalid_bindings() {
    let base = serde_json::json!({
        "version": 1, "module": "globals",
        "persistentTypes": [{"name":"Account", "kind":"struct", "fields":[]}],
        "transactionFunctions": [], "roots": [],
        "globals": [{"name":"global.0", "type":"Account", "nullable":false,
            "getter":"get0", "setter":"set0", "initialized":"0"}]
    });
    assert!(parse_kotlin_sidecar(serde_json::to_vec(&base).unwrap().as_slice()).is_ok());
    for (key, value) in [
        ("name", serde_json::json!("")),
        ("type", serde_json::json!("Missing")),
        ("nullable", serde_json::json!(true)),
        ("getter", serde_json::json!("set0")),
        ("initialized", serde_json::json!("")),
    ] {
        let mut metadata = base.clone();
        metadata["globals"][0][key] = value;
        assert!(
            parse_kotlin_sidecar(serde_json::to_vec(&metadata).unwrap().as_slice()).is_err(),
            "accepted invalid {key}"
        );
    }
    let mut duplicated = base.clone();
    duplicated["globals"]
        .as_array_mut()
        .unwrap()
        .push(base["globals"][0].clone());
    assert!(parse_kotlin_sidecar(serde_json::to_vec(&duplicated).unwrap().as_slice()).is_err());
}

#[test]
fn parses_bank_sidecar() {
    let json = br#"{
        "version": 1,
        "module": "transaction-kotlin-bank",
        "persistentTypes": [
            {
                "name": "Account",
                "kind": "struct",
                "fields": [
                    {
                        "name": "balance",
                        "kind": "i64",
                        "nullable": false
                    }
                ]
            }
        ],
        "transactionFunctions": ["transfer"],
        "roots": [
            {
                "name": "bank",
                "type": "Account",
                "nullable": false
            }
        ]
    }"#;

    let sidecar = parse_kotlin_sidecar(&json[..]).unwrap();
    assert_eq!(sidecar.version, 1);
    assert_eq!(sidecar.module, "transaction-kotlin-bank");
    assert_eq!(
        sidecar.persistent_types[0].kind,
        KotlinPersistentKind::Struct
    );
    assert_eq!(
        sidecar.persistent_types[0].fields[0].kind,
        KotlinFieldKind::I64
    );
}

#[test]
fn parses_generic_wasmgc_capture_policy() {
    let json = br#"{
        "version": 1,
        "module": "kotlin-collections",
        "gcWasm": {
            "capture": "allModuleGcTypes",
            "denyTypes": ["kotlin.coroutines.*", "kotlin.Throwable"]
        },
        "persistentTypes": [],
        "transactionFunctions": ["main"],
        "roots": [
            { "name": "profile", "type": "Profile", "nullable": true }
        ]
    }"#;

    let sidecar = parse_kotlin_sidecar(&json[..]).unwrap();
    assert_eq!(
        sidecar.gc_wasm.capture,
        KotlinGcWasmCapture::AllModuleGcTypes
    );
    assert_eq!(
        sidecar.gc_wasm.deny_types,
        vec!["kotlin.coroutines.*", "kotlin.Throwable"]
    );
}

#[test]
fn parses_copyable_types_and_sources() {
    let json = br#"{
        "version": 1,
        "module": "transaction-kotlin-bank",
        "persistentTypes": [
            {
                "name": "Account",
                "kind": "struct",
                "fields": []
            }
        ],
        "copyableTypes": [
            {
                "name": "TransferSource",
                "kind": "struct",
                "fields": [
                    {
                        "name": "account",
                        "kind": "ref",
                        "type": "Account",
                        "nullable": false
                    }
                ],
                "source": "serializable"
            },
            {
                "name": "TransferReceipt",
                "kind": "struct",
                "fields": [
                    {
                        "name": "source",
                        "kind": "ref",
                        "type": "TransferSource",
                        "nullable": false
                    },
                    {
                        "name": "account",
                        "kind": "ref",
                        "type": "Account",
                        "nullable": false
                    }
                ]
            }
        ],
        "transactionFunctions": ["transfer"],
        "roots": [
            {
                "name": "bank",
                "type": "Account",
                "nullable": false
            }
        ]
    }"#;

    let sidecar = parse_kotlin_sidecar(&json[..]).unwrap();
    assert_eq!(sidecar.gc_wasm.capture, KotlinGcWasmCapture::SidecarTypes);
    assert_eq!(sidecar.persistent_types.len(), 1);
    assert_eq!(sidecar.copyable_types.len(), 2);
    assert_eq!(
        sidecar.copyable_types[0].source,
        KotlinCopyableSource::Serializable
    );
    assert_eq!(
        sidecar.copyable_types[1].source,
        KotlinCopyableSource::TxCopyable
    );
}

#[test]
fn default_sidecar_accepts_builtin_copyable_ref_targets() {
    let json = br#"{
        "version": 1,
        "module": "builtin-copyable-targets",
        "persistentTypes": [
            {
                "name": "Bank",
                "kind": "struct",
                "fields": [
                    {
                        "name": "note",
                        "kind": "ref",
                        "type": "kotlin.String",
                        "nullable": true
                    }
                ]
            }
        ],
        "copyableTypes": [
            {
                "name": "Receipt",
                "kind": "struct",
                "fields": [
                    {
                        "name": "memo",
                        "kind": "ref",
                        "type": "kotlin.String",
                        "nullable": true
                    }
                ]
            }
        ],
        "transactionFunctions": ["transfer"],
        "roots": [
            {
                "name": "bank",
                "type": "Bank",
                "nullable": true
            }
        ]
    }"#;

    let sidecar = parse_kotlin_sidecar(&json[..]).unwrap();

    assert_eq!(sidecar.gc_wasm.capture, KotlinGcWasmCapture::SidecarTypes);
    assert_eq!(
        sidecar.persistent_types[0].fields[0].r#type.as_deref(),
        Some("kotlin.String")
    );
    assert_eq!(
        sidecar.copyable_types[0].fields[0].r#type.as_deref(),
        Some("kotlin.String")
    );
}

#[test]
fn old_sidecars_default_to_sidecar_only_capture() {
    let json = br#"{
        "version": 1,
        "module": "old",
        "persistentTypes": [
            { "name": "Root", "kind": "struct", "fields": [] }
        ],
        "transactionFunctions": [],
        "roots": [
            { "name": "root", "type": "Root", "nullable": true }
        ]
    }"#;

    let sidecar = parse_kotlin_sidecar(&json[..]).unwrap();
    assert_eq!(sidecar.gc_wasm.capture, KotlinGcWasmCapture::SidecarTypes);
    assert!(sidecar.gc_wasm.deny_types.is_empty());
}

#[test]
fn kotlin_sidecar_constructor_uses_default_gc_policy() {
    let sidecar = wasmtime_transaction_tools::kotlin_metadata::KotlinSidecar::new(
        "constructor-fixture",
        vec![],
        vec!["publish".into()],
        vec![],
    );

    assert_eq!(sidecar.version, 1);
    assert_eq!(sidecar.module, "constructor-fixture");
    assert_eq!(sidecar.gc_wasm.capture, KotlinGcWasmCapture::SidecarTypes);
    assert!(sidecar.gc_wasm.deny_types.is_empty());
    assert!(sidecar.copyable_types.is_empty());
}

#[test]
fn rejects_duplicate_persistent_type_names() {
    let json = br#"{
        "version": 1,
        "module": "transaction-kotlin-bank",
        "persistentTypes": [
            {
                "name": "Account",
                "kind": "struct",
                "fields": []
            },
            {
                "name": "Account",
                "kind": "struct",
                "fields": []
            }
        ],
        "transactionFunctions": ["transfer"],
        "roots": []
    }"#;

    let err = parse_kotlin_sidecar(&json[..]).unwrap_err().to_string();
    assert!(err.contains("duplicate persistent type name"));
}

#[test]
fn rejects_copyable_types_that_are_already_persistent() {
    let json = br#"{
        "version": 1,
        "module": "transaction-kotlin-bank",
        "persistentTypes": [
            {
                "name": "Account",
                "kind": "struct",
                "fields": []
            }
        ],
        "copyableTypes": [
            {
                "name": "Account",
                "kind": "struct",
                "fields": []
            }
        ],
        "transactionFunctions": ["transfer"],
        "roots": []
    }"#;

    let err = parse_kotlin_sidecar(&json[..]).unwrap_err().to_string();
    assert!(err.contains("@TxnClass already implies TxCopyable"));
}

#[test]
fn rejects_duplicate_copyable_type_names() {
    let json = br#"{
        "version": 1,
        "module": "transaction-kotlin-bank",
        "persistentTypes": [],
        "copyableTypes": [
            {
                "name": "TransferReceipt",
                "kind": "struct",
                "fields": []
            },
            {
                "name": "TransferReceipt",
                "kind": "struct",
                "fields": []
            }
        ],
        "transactionFunctions": ["transfer"],
        "roots": []
    }"#;

    let err = parse_kotlin_sidecar(&json[..]).unwrap_err().to_string();
    assert!(err.contains("duplicate copyable type name: TransferReceipt"));
}

#[test]
fn rejects_copyable_ref_fields_without_known_targets() {
    let json = br#"{
        "version": 1,
        "module": "bad",
        "persistentTypes": [
            {
                "name": "Account",
                "kind": "struct",
                "fields": []
            }
        ],
        "copyableTypes": [
            {
                "name": "TransferReceipt",
                "kind": "struct",
                "fields": [
                    { "name": "account", "kind": "ref", "type": "Account", "nullable": false },
                    { "name": "peer", "kind": "ref", "type": "UnknownReceipt", "nullable": false }
                ]
            }
        ],
        "transactionFunctions": [],
        "roots": []
    }"#;

    let err = parse_kotlin_sidecar(&json[..]).unwrap_err().to_string();
    assert!(err.contains(
        "copyable type TransferReceipt field peer references unknown persistent or copyable type: UnknownReceipt"
    ));
}

#[test]
fn rejects_unknown_root_type() {
    let json = br#"{
        "version": 1,
        "module": "transaction-kotlin-bank",
        "persistentTypes": [],
        "transactionFunctions": ["transfer"],
        "roots": [
            {
                "name": "bank",
                "type": "Bank",
                "nullable": false
            }
        ]
    }"#;

    let err = parse_kotlin_sidecar(&json[..]).unwrap_err().to_string();
    assert!(err.contains("unknown root type"));
}

#[test]
fn rejects_unknown_json_fields() {
    let json = br#"{
        "version": 1,
        "module": "bad",
        "persistentTypes": [
            {
                "name": "Account",
                "kind": "struct",
                "fileds": []
            }
        ],
        "transactionFunctions": [],
        "roots": []
    }"#;

    let err = parse_kotlin_sidecar(&json[..]).unwrap_err().to_string();
    assert!(err.contains("unknown field"));
}

#[test]
fn rejects_duplicate_transaction_function_names() {
    let json = br#"{
        "version": 1,
        "module": "bad",
        "persistentTypes": [],
        "transactionFunctions": ["transfer", "transfer"],
        "roots": []
    }"#;

    let err = parse_kotlin_sidecar(&json[..]).unwrap_err().to_string();
    assert!(err.contains("duplicate transaction function name"));
}

#[test]
fn rejects_duplicate_root_names() {
    let json = br#"{
        "version": 1,
        "module": "bad",
        "persistentTypes": [
            { "name": "Bank", "kind": "struct", "fields": [] }
        ],
        "transactionFunctions": [],
        "roots": [
            { "name": "bank", "type": "Bank", "nullable": false },
            { "name": "bank", "type": "Bank", "nullable": false }
        ]
    }"#;

    let err = parse_kotlin_sidecar(&json[..]).unwrap_err().to_string();
    assert!(err.contains("duplicate root name"));
}

#[test]
fn rejects_duplicate_field_names() {
    let json = br#"{
        "version": 1,
        "module": "bad",
        "persistentTypes": [
            {
                "name": "Account",
                "kind": "struct",
                "fields": [
                    { "name": "balance", "kind": "i64", "nullable": false },
                    { "name": "balance", "kind": "i64", "nullable": false }
                ]
            }
        ],
        "transactionFunctions": [],
        "roots": []
    }"#;

    let err = parse_kotlin_sidecar(&json[..]).unwrap_err().to_string();
    assert!(err.contains("duplicate field name"));
}

#[test]
fn rejects_ref_fields_without_known_targets() {
    let json = br#"{
        "version": 1,
        "module": "bad",
        "persistentTypes": [
            {
                "name": "Bank",
                "kind": "struct",
                "fields": [
                    { "name": "alice", "kind": "ref", "type": "Account", "nullable": false }
                ]
            }
        ],
        "transactionFunctions": [],
        "roots": []
    }"#;

    let err = parse_kotlin_sidecar(&json[..]).unwrap_err().to_string();
    assert!(err.contains("references unknown persistent type"));
}

#[test]
fn rejects_invalid_array_and_struct_layouts() {
    let struct_json = br#"{
        "version": 1,
        "module": "bad",
        "persistentTypes": [
            {
                "name": "Account",
                "kind": "struct",
                "fields": [],
                "element": { "name": "item", "kind": "i64", "nullable": false }
            }
        ],
        "transactionFunctions": [],
        "roots": []
    }"#;
    let struct_err = parse_kotlin_sidecar(&struct_json[..])
        .unwrap_err()
        .to_string();
    assert!(struct_err.contains("must not define an element"));

    let array_json = br#"{
        "version": 1,
        "module": "bad",
        "persistentTypes": [
            {
                "name": "Accounts",
                "kind": "array",
                "fields": []
            }
        ],
        "transactionFunctions": [],
        "roots": []
    }"#;
    let array_err = parse_kotlin_sidecar(&array_json[..])
        .unwrap_err()
        .to_string();
    assert!(array_err.contains("must define an element"));
}

#[test]
fn rejects_empty_names() {
    let cases: &[(&[u8], &str)] = &[
        (
            br#"{
                "version": 1,
                "module": "bad",
                "persistentTypes": [
                    { "name": "", "kind": "struct", "fields": [] }
                ],
                "transactionFunctions": [],
                "roots": []
            }"#,
            "persistent type name must not be empty",
        ),
        (
            br#"{
                "version": 1,
                "module": "bad",
                "persistentTypes": [],
                "transactionFunctions": [""],
                "roots": []
            }"#,
            "transaction function name must not be empty",
        ),
        (
            br#"{
                "version": 1,
                "module": "bad",
                "persistentTypes": [
                    {
                        "name": "Account",
                        "kind": "struct",
                        "fields": [
                            { "name": "", "kind": "i64", "nullable": false }
                        ]
                    }
                ],
                "transactionFunctions": [],
                "roots": []
            }"#,
            "field name in persistent type Account must not be empty",
        ),
        (
            br#"{
                "version": 1,
                "module": "bad",
                "persistentTypes": [
                    {
                        "name": "Accounts",
                        "kind": "array",
                        "element": { "name": "", "kind": "i64", "nullable": false }
                    }
                ],
                "transactionFunctions": [],
                "roots": []
            }"#,
            "array element name in persistent type Accounts must not be empty",
        ),
        (
            br#"{
                "version": 1,
                "module": "bad",
                "persistentTypes": [
                    { "name": "Bank", "kind": "struct", "fields": [] }
                ],
                "transactionFunctions": [],
                "roots": [
                    { "name": "", "type": "Bank", "nullable": false }
                ]
            }"#,
            "root name must not be empty",
        ),
    ];

    for (json, expected) in cases {
        let err = parse_kotlin_sidecar(*json).unwrap_err().to_string();
        assert!(
            err.contains(expected),
            "expected {expected:?} in error {err:?}"
        );
    }
}
