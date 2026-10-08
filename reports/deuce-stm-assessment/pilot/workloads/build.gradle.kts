@file:OptIn(org.jetbrains.kotlin.gradle.ExperimentalWasmDsl::class)

plugins {
    kotlin("multiplatform")
}

kotlin {
    wasmWasi {
        binaries.executable()
    }
    sourceSets {
        wasmWasiMain.dependencies {
            implementation(project(":sdk"))
        }
    }
}
