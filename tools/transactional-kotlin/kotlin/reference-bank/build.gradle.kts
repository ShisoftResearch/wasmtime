@file:OptIn(org.jetbrains.kotlin.gradle.ExperimentalWasmDsl::class)

plugins { kotlin("multiplatform") }

val txnGlobalParser by configurations.creating
dependencies { txnGlobalParser("org.jetbrains.kotlin:kotlin-compiler-embeddable:2.4.0") }

val generateTxnGlobals by tasks.registering(TxnGlobalFrontend::class) {
    parserClasspath.from(txnGlobalParser)
    sources.set(layout.projectDirectory.dir("src/wasmWasiMain/kotlin"))
    metadata.set(layout.projectDirectory.file("twasm.kotlin.json"))
    destination.set(layout.buildDirectory.dir("txnGlobals"))
}

kotlin {
    compilerOptions {
        if (providers.gradleProperty("twasmTarget").orNull == "simple-transactions") {
            freeCompilerArgs.add("-Xwasm-use-traps-instead-of-exceptions")
        }
    }
    wasmWasi {
        nodejs()
        binaries.executable()
    }
    sourceSets {
        wasmWasiMain {
            kotlin.setSrcDirs(listOf(generateTxnGlobals.flatMap { it.destination }.map { it.dir("sources") }))
            dependencies { implementation(project(":sdk")) }
        }
    }
}
