@file:OptIn(kotlin.wasm.ExperimentalWasmInterop::class)

package twasm

import kotlin.wasm.WasmImport

@PublishedApi
@WasmImport("twasm.transaction", "begin")
internal external fun wasmTransactionBegin()

@PublishedApi
@WasmImport("twasm.transaction", "end_result")
internal external fun wasmTransactionEnd(): Boolean

@WasmImport("twasm.transaction", "abort")
@PublishedApi
internal external fun wasmTransactionAbort(code: Int)

actual inline fun <T> transaction(block: () -> T): T {
    wasmTransactionBegin()
    val result = block()
    if (!wasmTransactionEnd()) {
        throw TransactionAbortedException()
    }
    return result
}

actual inline fun abortTransaction(code: Int) {
    wasmTransactionAbort(code)
}

