use libtest_mimic::{Arguments, FormatSetting, Trial};
use std::sync::{Condvar, LazyLock, Mutex};
use wasmtime::{
    Config, Enabled, Engine, InstanceAllocationStrategy, PoolingAllocationConfig, bail,
    error::Context as _,
};
use wasmtime_test_util::wast::{Collector, Compiler, WastConfig, WastTest, limits};
use wasmtime_wast::{Async, SpectestConfig, WastContext};

fn main() {
    env_logger::init();

    let tests = if cfg!(miri) {
        Vec::new()
    } else {
        wasmtime_test_util::wast::find_tests(env!("CARGO_MANIFEST_DIR").as_ref()).unwrap()
    };

    let mut trials = Vec::new();

    // Check for if we are only running GC-related tests.
    let gc_keywords = std::env::var("WASMTIME_TEST_GC_KEYWORDS")
        .ok()
        .map(|s| s.split(" ").map(|s| s.to_string()).collect::<Vec<_>>());

    let mut add_trial = |test: &WastTest, config: WastConfig, persistent: bool| {
        let mvcc_conflict_fixture = cfg!(feature = "transaction-mvcc")
            && test.transaction_proposal().is_some()
            && test
                .path
                .file_name()
                .is_some_and(|name| name == "tconflict-basic.wast");
        let name = match test.transaction_proposal() {
            Some(suite) => format!(
                "{}/{}/{}",
                if persistent {
                    "transaction-pglobal"
                } else if mvcc_conflict_fixture {
                    "transaction-mvcc"
                } else {
                    "transaction-proposal"
                },
                suite.name(),
                test.path.file_name().unwrap().to_str().unwrap()
            ),
            None => format!(
                "{:?}/{}{}{}",
                config.compiler,
                if config.pooling { "pooling/" } else { "" },
                if config.collector != Collector::Auto {
                    format!("{:?}/", config.collector)
                } else {
                    String::new()
                },
                test.path.to_str().unwrap()
            ),
        };

        // Don't add this trial if we are only running GC-related tests and it
        // doesn't look like a GC-related test.
        if let Some(ks) = &gc_keywords {
            if config.collector == Collector::Auto && !ks.iter().any(|kw| name.contains(kw)) {
                return;
            }
        }

        let trial = Trial::test(name, {
            let mut test = test.clone();
            move || {
                let result = (|| {
                    if mvcc_conflict_fixture {
                        test.contents = mvcc_conflict_fixture_contents(&test.contents)?;
                    }
                    if persistent {
                        test.contents =
                            wasmtime_test_util::wast::persistent_global_wast(&test.contents)
                                .ok_or_else(|| {
                                    wasmtime::format_err!(
                                        "persistent mirror has no transactional globals"
                                    )
                                })?;
                        test.contents = persistent_global_binary_fixtures(&test.contents)?;
                    }
                    run_wast(&test, config)
                })();
                result.map_err(|error| format!("{error:?}").into())
            }
        });

        trials.push(trial);
    };

    // List of supported compilers, filtered by what our current host supports.
    let mut compilers = vec![Compiler::CraneliftNative, Compiler::Winch];
    compilers.retain(|c| c.supports_host());

    // Only test one compiler in ASAN since we're mostly interested in testing
    // runtime code, not compiler-generated code.
    if cfg!(asan) {
        compilers.truncate(1);
    }

    // Run each wast test in a few interesting configuration combinations, but
    // leave the full combinatorial matrix and such to fuzz testing which
    // configures many more settings than those configured here.
    for test in tests {
        if test.config.stack_switching() && !cfg!(all(target_arch = "x86_64", target_os = "linux"))
        {
            continue;
        }

        if test.transaction_proposal().is_some() {
            add_trial(
                &test,
                WastConfig {
                    compiler: Compiler::CraneliftNative,
                    pooling: false,
                    collector: Collector::Auto,
                },
                false,
            );
            if wasmtime_test_util::wast::persistent_global_wast(&test.contents).is_some() {
                add_trial(
                    &test,
                    WastConfig {
                        compiler: Compiler::CraneliftNative,
                        pooling: false,
                        collector: Collector::Auto,
                    },
                    true,
                );
            }
            continue;
        }

        // Run this test in all supported compilers.
        for compiler in compilers.iter().copied() {
            add_trial(
                &test,
                WastConfig {
                    compiler,
                    pooling: false,
                    collector: Collector::Auto,
                },
                false,
            );
        }
    }

    // There's a lot of tests so print only a `.` to keep the output a
    // bit more terse by default.
    if cfg!(feature = "transaction") {
        trials.push(Trial::test(
            "transaction-pglobal/binary-mirror-contract",
            || {
                verify_persistent_global_binary_mirror()
                    .map_err(|error| format!("{error:?}").into())
            },
        ));
    }
    let mut args = Arguments::from_args();
    if args.format.is_none() {
        args.format = Some(FormatSetting::Terse);
    }
    libtest_mimic::run(&args, trials).exit()
}

#[derive(Debug, PartialEq, Eq)]
struct ConflictFixtureAction {
    transactional: bool,
    asserted: bool,
    name: String,
    arguments: Vec<i32>,
}

fn persistent_global_binary_fixtures(contents: &str) -> wasmtime::Result<String> {
    use wast::lexer::{Lexer, TokenKind};

    let mut lists: Vec<Vec<wast::lexer::Token>> = Vec::new();
    let mut replacements = Vec::new();
    for token in Lexer::new(contents).iter(0) {
        let token = token?;
        match token.kind {
            TokenKind::LParen => lists.push(Vec::new()),
            TokenKind::RParen => {
                let tokens = lists.pop().unwrap();
                if tokens
                    .first()
                    .is_none_or(|token| token.src(contents) != "module")
                    || !tokens.iter().any(|token| token.src(contents) == "binary")
                {
                    continue;
                }
                let strings: Vec<_> = tokens
                    .into_iter()
                    .filter(|token| token.kind == TokenKind::String)
                    .collect();
                if strings.is_empty() {
                    continue;
                }
                let original: Vec<u8> = strings
                    .iter()
                    .flat_map(|token| token.string(contents).into_owned())
                    .collect();
                let mirrored = persistent_global_binary(&original);
                if mirrored != original {
                    let encoded = mirrored
                        .iter()
                        .map(|byte| format!("\\{byte:02x}"))
                        .collect::<String>();
                    let start = strings.first().unwrap().offset;
                    let last = strings.last().unwrap();
                    replacements.push((
                        start..last.offset + last.len as usize,
                        format!("\"{encoded}\""),
                    ));
                }
            }
            TokenKind::Whitespace | TokenKind::LineComment | TokenKind::BlockComment => {}
            _ => {
                if let Some(tokens) = lists.last_mut() {
                    tokens.push(token);
                }
            }
        }
    }
    let mut mirrored = contents.to_owned();
    for (range, replacement) in replacements.into_iter().rev() {
        mirrored.replace_range(range, &replacement);
    }
    Ok(mirrored)
}

fn persistent_global_binary(original: &[u8]) -> Vec<u8> {
    use wasmparser::{BinaryReader, ConstExpr, Payload, TypeRef, ValType};

    let mut mirrored = original.to_vec();
    for payload in wasmparser::Parser::new(0).parse_all(original) {
        let Ok(payload) = payload else { break };
        match payload {
            Payload::GlobalSection(section) => {
                let start = section.original_position() as usize;
                let mut reader =
                    BinaryReader::new(&original[start..section.range().end as usize], start as u64);
                for _ in 0..section.count() {
                    if reader.read::<ValType>().is_err() {
                        break;
                    }
                    let offset = reader.original_position() as usize;
                    let Ok(flags) = reader.read_u8() else { break };
                    if flags & 0x40 != 0 {
                        mirrored[offset] |= 0x10;
                    }
                    if reader.read::<ConstExpr>().is_err() {
                        break;
                    }
                }
            }
            Payload::ImportSection(section) => {
                let start = section.original_position() as usize;
                let mut reader =
                    BinaryReader::new(&original[start..section.range().end as usize], start as u64);
                for _ in 0..section.count() {
                    let Ok(module) = reader.read_string() else {
                        break;
                    };
                    let Ok(name) = reader.read_string() else {
                        break;
                    };
                    let name_offset = reader.original_position() as usize - name.len();
                    let kind_offset = reader.original_position() as usize;
                    let mut probe = reader.clone();
                    if probe.read_u8().ok() == Some(0x43) {
                        mirrored[kind_offset] = 0x53;
                        if module == "spectest"
                            && matches!(
                                name,
                                "tglobal_i32" | "tglobal_i64" | "tglobal_f32" | "tglobal_f64"
                            )
                        {
                            mirrored[name_offset] = b'p';
                        }
                        if probe.read::<ValType>().is_ok() {
                            let offset = probe.original_position() as usize;
                            if let Ok(flags) = probe.read_u8() {
                                if flags & 0x40 != 0 {
                                    mirrored[offset] |= 0x10;
                                }
                            }
                        }
                    }
                    if reader.read::<TypeRef>().is_err() {
                        break;
                    }
                }
            }
            Payload::ExportSection(section) => {
                let start = section.original_position() as usize;
                let mut reader =
                    BinaryReader::new(&original[start..section.range().end as usize], start as u64);
                for _ in 0..section.count() {
                    if reader.read_string().is_err() {
                        break;
                    }
                    let offset = reader.original_position() as usize;
                    if reader.read_u8().ok() == Some(0x43) {
                        mirrored[offset] = 0x53;
                    }
                    if reader.read_var_u32().is_err() {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    mirrored
}

fn verify_persistent_global_binary_mirror() -> wasmtime::Result<()> {
    let source = r#"(module
      (import "spectest" "tglobal_i32" (tglobal $import i32))
      (global $ordinary (export "ordinary") i64 (i64.const 9))
      (tglobal $first (export "first") i32 (tglobal.get $import))
      (tglobal $second (export "second") (mut i32) (i32.const 7))
      (tfunc (export "read") (result i32) (tglobal.get $second)))"#;
    let original = wat::parse_str(source)?;
    let expected = wat::parse_str(
        source
            .replace("(tglobal ", "(pglobal ")
            .replace("\"tglobal_i32\"", "\"pglobal_i32\""),
    )?;
    let mirrored = persistent_global_binary(&original);
    assert_eq!(mirrored, expected);
    wasmparser::Validator::new().validate_all(&mirrored)?;
    assert_eq!(persistent_global_binary(&mirrored), mirrored);
    let encoded = original
        .iter()
        .map(|byte| format!("\\{byte:02x}"))
        .collect::<String>();
    let midpoint = encoded.len() / 6 * 3;
    let fixture = format!(
        "(module binary \"{}\" ;; split payload\n \"{}\")",
        &encoded[..midpoint],
        &encoded[midpoint..]
    );
    let mirrored_fixture = persistent_global_binary_fixtures(&fixture)?;
    let buffer = wast::parser::ParseBuffer::new(&mirrored_fixture)?;
    let mut fixture = wast::parser::parse::<wast::Wast>(&buffer)?;
    let wast::WastDirective::Module(module) = &mut fixture.directives[0] else {
        bail!("binary mirror is not a module");
    };
    assert_eq!(module.encode()?, expected);
    let malformed = [
        0, 0x61, 0x73, 0x6d, 1, 0, 0, 0, 6, 6, 1, 0x7f, 0x44, 0x41, 0, 0x0b,
    ];
    let invalid_mirror = persistent_global_binary(&malformed);
    assert_eq!(invalid_mirror[12], 0x54);
    assert!(
        wasmparser::Validator::new()
            .validate_all(&invalid_mirror)
            .is_err()
    );
    Ok(())
}

fn conflict_fixture_actions(
    contents: &str,
    allow_module: bool,
) -> wasmtime::Result<Vec<ConflictFixtureAction>> {
    use wast::{Wast, WastArg, WastDirective, WastExecute, core::WastArgCore, parser};

    let buffer = parser::ParseBuffer::new(contents)?;
    let fixture = parser::parse::<Wast>(&buffer)?;
    let mut actions = Vec::new();
    for directive in fixture.directives {
        let (invoke, asserted) = match directive {
            WastDirective::Module(_) if allow_module => continue,
            WastDirective::Invoke(invoke) => (invoke, false),
            WastDirective::AssertReturn {
                exec: WastExecute::Invoke(invoke),
                ..
            } => (invoke, true),
            _ => bail!("unexpected conflict fixture directive"),
        };
        wasmtime::ensure!(
            invoke.module.is_none(),
            "unexpected named module invocation"
        );
        let arguments = invoke
            .args
            .into_iter()
            .map(|argument| match argument {
                WastArg::Core(WastArgCore::I32(value)) => Ok(value),
                _ => bail!("unexpected conflict fixture argument"),
            })
            .collect::<wasmtime::Result<Vec<_>>>()?;
        actions.push(ConflictFixtureAction {
            transactional: contents[invoke.span.offset()..].starts_with("tinvoke"),
            asserted,
            name: invoke.name.to_owned(),
            arguments,
        });
    }
    Ok(actions)
}

fn mvcc_conflict_fixture_contents(original: &str) -> wasmtime::Result<String> {
    let (module, _) = original
        .split_once("(assert_return")
        .ok_or_else(|| wasmtime::format_err!("conflict fixture has no assertions"))?;
    let assertions = include_str!("transaction-mvcc/tconflict-basic.wast");
    let mut expected_actions = Vec::new();
    for action in conflict_fixture_actions(original, true)? {
        let fresh_read = if action.transactional
            && action.name == "trun_tglobal_set_as_tid"
            && (action.arguments == [1, 100, 1] || action.arguments == [0, 200, 1])
        {
            Some(ConflictFixtureAction {
                transactional: true,
                asserted: true,
                name: "trun_tglobal_get_as_tid".to_owned(),
                arguments: vec![action.arguments[0]],
            })
        } else {
            None
        };
        expected_actions.push(action);
        expected_actions.extend(fresh_read);
    }
    wasmtime::ensure!(
        conflict_fixture_actions(assertions, false)? == expected_actions,
        "MVCC conflict expectations must preserve every proposal action in order, plus the two fresh-snapshot checks"
    );
    Ok(format!("{module}{assertions}"))
}

fn run_wast(test: &WastTest, config: WastConfig) -> wasmtime::Result<()> {
    let test_config = test.config.clone();

    // Determine whether this test is expected to fail or pass. Regardless the
    // test is executed and the result of the execution is asserted to match
    // this expectation. Note that this means that the test can't, for example,
    // panic or segfault as a result.
    //
    // Updates to whether a test should pass or fail should be done in the
    // `crates/test-util/src/wast.rs` file.
    let should_fail = test.should_fail(&config);

    let multi_memory = test_config.multi_memory();
    let test_hogs_memory = test_config.hogs_memory();
    let relaxed_simd = test_config.relaxed_simd();

    let is_cranelift = match config.compiler {
        Compiler::CraneliftNative | Compiler::CraneliftPulley => true,
        _ => false,
    };

    let mut cfg = Config::new();
    cfg.shared_memory(true);
    wasmtime_test_util::wasmtime_wast::apply_test_config(&mut cfg, &test_config);
    wasmtime_test_util::wasmtime_wast::apply_wast_config(&mut cfg, &config);

    if is_cranelift {
        cfg.cranelift_debug_verifier(true);
        cfg.cranelift_wasmtime_debug_checks(true);
    }

    // By default we'll allocate huge chunks (6gb) of the address space for each
    // linear memory. This is typically fine but when we emulate tests with QEMU
    // it turns out that it causes memory usage to balloon massively. Leave a
    // knob here so on CI we can cut down the memory usage of QEMU and avoid the
    // OOM killer.
    //
    // Locally testing this out this drops QEMU's memory usage running this
    // tests suite from 10GiB to 600MiB. Previously we saw that crossing the
    // 10GiB threshold caused our processes to get OOM killed on CI.
    //
    // Note that this branch is also taken for 32-bit platforms which generally
    // can't test much of the pooling allocator as the virtual address space is
    // so limited.
    if cfg!(target_pointer_width = "32") || std::env::var("WASMTIME_TEST_NO_HOG_MEMORY").is_ok() {
        // The pooling allocator hogs ~6TB of virtual address space for each
        // store, so if we don't to hog memory then ignore pooling tests.
        if config.pooling {
            return Ok(());
        }

        // If the test allocates a lot of memory, that's considered "hogging"
        // memory, so skip it.
        if test_hogs_memory {
            return Ok(());
        }

        // Don't use 4gb address space reservations when not hogging memory, and
        // also don't reserve lots of memory after dynamic memories for growth
        // (makes growth slower).
        cfg.memory_reservation(2 * u64::from(wasmtime_environ::Memory::DEFAULT_PAGE_SIZE));
        cfg.memory_reservation_for_growth(0);

        let small_guard = 64 * 1024;
        cfg.memory_guard_size(small_guard);
    }

    let _pooling_lock = if config.pooling {
        // Some memory64 tests take more than 4gb of resident memory to test,
        // but we don't want to configure the pooling allocator to allow that
        // (that's a ton of memory to reserve), so we skip those tests.
        if test_hogs_memory {
            return Ok(());
        }

        // Reduce the virtual memory required to run multi-memory-based tests.
        //
        // The configuration parameters below require that a bare minimum
        // virtual address space reservation of 450*9*805*65536 == 200G be made
        // to support each test. If 6G reservations are made for each linear
        // memory then not that many tests can run concurrently with much else.
        //
        // When multiple memories are used and are configured in the pool then
        // force the usage of static memories without guards to reduce the VM
        // impact.
        let max_memory_size = limits::MEMORY_SIZE;
        if multi_memory {
            cfg.memory_reservation(max_memory_size as u64);
            cfg.memory_reservation_for_growth(0);
            cfg.memory_guard_size(0);
        }

        let mut pool = PoolingAllocationConfig::default();
        pool.total_memories(limits::MEMORIES * 2)
            .max_memory_protection_keys(2)
            .max_memory_size(max_memory_size)
            .max_memories_per_module(if multi_memory {
                limits::MEMORIES_PER_MODULE
            } else {
                1
            })
            .max_tables_per_module(limits::TABLES_PER_MODULE);

        // When testing, we may choose to start with MPK force-enabled to ensure
        // we use that functionality.
        if std::env::var("WASMTIME_TEST_FORCE_MPK").is_ok() {
            pool.memory_protection_keys(Enabled::Yes);
        }

        cfg.allocation_strategy(InstanceAllocationStrategy::Pooling(pool));
        Some(lock_pooling())
    } else {
        None
    };

    let mut engines = vec![(Engine::new(&cfg), "default")];

    // For tests that use relaxed-simd test both the default engine and the
    // guaranteed-deterministic engine to ensure that both the 'native'
    // semantics of the instructions plus the canonical semantics work.
    if relaxed_simd {
        engines.push((
            Engine::new(cfg.relaxed_simd_deterministic(true)),
            "deterministic",
        ));
    }

    for (engine, desc) in engines {
        let result = engine.and_then(|engine| {
            let mut wast_context = WastContext::new(&engine, Async::Yes, |_store| {});
            wast_context.generate_dwarf(true);
            wast_context.register_spectest(&SpectestConfig {
                use_shared_memory: true,
                suppress_prints: true,
                transaction_helpers: test.transaction_proposal().is_some(),
            })?;

            // Ignore error messages for spec tests because Wasmtime will often
            // differ in exact wording from the upstream spec interpreter.
            if test.config.spec_test.unwrap_or(false) {
                wast_context.ignore_error_messages(true);
            }
            if test
                .path
                .to_str()
                .is_some_and(|s| s.contains("misc_testsuite"))
            {
                wast_context.register_wasmtime()?;
            }
            wast_context
                .run_wast(test.path.to_str().unwrap(), test.contents.as_bytes())
                .with_context(|| format!("failed to run spec test with {desc} engine"))
        });

        if should_fail {
            if result.is_ok() {
                bail!("this test is flagged as should-fail but it succeeded")
            }
        } else {
            result?;
        }
    }

    Ok(())
}

// The pooling tests make about 6TB of address space reservation which means
// that we shouldn't let too many of them run concurrently at once. On
// high-cpu-count systems (e.g. 80 threads) this leads to mmap failures because
// presumably too much of the address space has been reserved with our limits
// specified above. By keeping the number of active pooling-related tests to a
// specified maximum we can put a cap on the virtual address space reservations
// made.
fn lock_pooling() -> impl Drop {
    const MAX_CONCURRENT_POOLING: u32 = 4;

    static ACTIVE: LazyLock<MyState> = LazyLock::new(MyState::default);

    #[derive(Default)]
    struct MyState {
        lock: Mutex<u32>,
        waiters: Condvar,
    }

    impl MyState {
        fn lock(&self) -> impl Drop + '_ {
            let state = self.lock.lock().unwrap();
            let mut state = self
                .waiters
                .wait_while(state, |cnt| *cnt >= MAX_CONCURRENT_POOLING)
                .unwrap();
            *state += 1;
            LockGuard { state: self }
        }
    }

    struct LockGuard<'a> {
        state: &'a MyState,
    }

    impl Drop for LockGuard<'_> {
        fn drop(&mut self) {
            *self.state.lock.lock().unwrap() -= 1;
            self.state.waiters.notify_one();
        }
    }

    ACTIVE.lock()
}
