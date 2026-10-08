@file:OptIn(kotlin.wasm.ExperimentalWasmInterop::class)

import kotlin.wasm.WasmExport
import twasm.transaction

@WasmExport
fun lowerBound(): Boolean {
    val values = transaction { LongArray(1) }
    var caught = false
    try {
        transaction { values[-1] = 3L }
    } catch (_: IndexOutOfBoundsException) {
        caught = true
    }
    return caught
}

@WasmExport
fun upperBound(): Boolean {
    val values = transaction { LongArray(1) }
    var caught = false
    try {
        transaction { values[values.size] = 3L }
    } catch (_: IndexOutOfBoundsException) {
        caught = true
    }
    return caught
}

fun main() {}
