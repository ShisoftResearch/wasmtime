@file:OptIn(kotlin.wasm.ExperimentalWasmInterop::class)

// A key-value store on a persistent HashMap: the Kotlin counterpart of
// examples/transaction-rust/kv, with the same exports. The Kotlin standard
// library has no sorted map, so `rangeSum` scans every entry, where the Rust
// guest walks a `BTreeMap` range.
//
// An aborted export returns ABORTED and lastAbortCode() reports the code.

import kotlin.wasm.WasmExport
import twasm.TransactionAbortedException
import twasm.TxnClass
import twasm.TxnPersistent
import twasm.abortTransaction
import twasm.transaction

const val NOT_FOUND = 2
const val REQUESTED = 3

/** Returned by an export whose transaction aborted. */
const val ABORTED = Long.MIN_VALUE

@TxnClass
class Store(val map: HashMap<Long, Long>)

@TxnPersistent
var store: Store = Store(HashMap())

// Ordinary memory, written only outside transactions.
var lastAbort = 0

@WasmExport
fun lastAbortCode(): Int = lastAbort

/** Inserts `value`, returning the previous value or Long.MIN_VALUE + 1. */
@WasmExport
fun put(key: Long, value: Long): Long {
    lastAbort = 0
    return try {
        transaction { store.map.put(key, value) ?: (Long.MIN_VALUE + 1) }
    } catch (aborted: TransactionAbortedException) {
        lastAbort = aborted.code
        ABORTED
    }
}

@WasmExport
fun putThenAbort(key: Long, value: Long): Long {
    lastAbort = 0
    return try {
        transaction {
            store.map.put(key, value)
            abortTransaction(REQUESTED)
            0L
        }
    } catch (aborted: TransactionAbortedException) {
        lastAbort = aborted.code
        ABORTED
    }
}

@WasmExport
fun get(key: Long): Long {
    lastAbort = 0
    return try {
        transaction {
            val value = store.map.get(key)
            if (value == null) {
                abortTransaction(NOT_FOUND)
                0L
            } else {
                value
            }
        }
    } catch (aborted: TransactionAbortedException) {
        lastAbort = aborted.code
        ABORTED
    }
}

@WasmExport
fun remove(key: Long): Long {
    lastAbort = 0
    return try {
        transaction {
            val value = store.map.remove(key)
            if (value == null) {
                abortTransaction(NOT_FOUND)
                0L
            } else {
                value
            }
        }
    } catch (aborted: TransactionAbortedException) {
        lastAbort = aborted.code
        ABORTED
    }
}

@WasmExport
fun len(): Long = transaction { store.map.size.toLong() }

/** Sum of values with keys in `lo until hi`. */
@WasmExport
fun rangeSum(lo: Long, hi: Long): Long = transaction {
    var sum = 0L
    for ((key, value) in store.map) {
        if (key >= lo && key < hi) {
            sum += value
        }
    }
    sum
}

fun main() {}
