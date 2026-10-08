@file:OptIn(kotlin.wasm.ExperimentalWasmInterop::class)

import kotlin.wasm.WasmExport
import kotlin.wasm.WasmImport
import twasm.TxnClass
import twasm.TransactionAbortedException
import twasm.TxnPersistent
import twasm.abortTransaction
import twasm.transaction

@TxnClass
class Counter(var count: Int)

@TxnClass
class Updates {
    var integer = 0
    var long = 0L
    var double = 0.0
    var objectValue: Any? = null
    var stringValue: String? = null
    val integers = IntArray(1)
    val longs = LongArray(1)
    val doubles = DoubleArray(1)
    val objects = arrayOfNulls<Any>(1)
    val strings = arrayOfNulls<String>(1)
}

@TxnPersistent
var counter: Counter = Counter(0)

@TxnPersistent
var updates: Updates = Updates()

@WasmImport("deuce.concurrent", "pause")
external fun pauseAfterRead()

@WasmImport("deuce.concurrent", "user_abort")
external fun signalUserAbort()

@WasmExport
fun incrementAttempt(): Int {
    try {
        transaction {
            val previous = counter.count
            pauseAfterRead()
            counter.count = previous + 1
        }
    } catch (_: TransactionAbortedException) {
        return 0
    }
    return 1
}

@WasmExport
fun cappedAttempt(): Int {
    try {
        transaction {
            val previous = counter.count
            pauseAfterRead()
            counter.count = previous + 1
            if (counter.count > 90) {
                signalUserAbort()
                abortTransaction(7)
            }
        }
    } catch (_: TransactionAbortedException) {
        return 0
    }
    return 1
}

@WasmExport
fun updateAttempt(): Int {
    try {
        transaction {
            val previous = updates.integer
            pauseAfterRead()
            updates.integer = previous + 1
            updates.long++
            updates.double++
            updates.objectValue = Any()
            updates.stringValue = "a"
            updates.integers[0]++
            updates.longs[0]++
            updates.doubles[0]++
            updates.objects[0] = Any()
            updates.strings[0] = "a"
        }
    } catch (_: TransactionAbortedException) {
        return 0
    }
    return 1
}

@WasmExport
fun counterValue(): Int = transaction { counter.count }

@WasmExport
fun verifyUpdates(expected: Int): Boolean = transaction {
    updates.integer == expected && updates.long == expected.toLong() &&
        updates.double == expected.toDouble() && updates.objectValue != null &&
        updates.stringValue == "a" && updates.integers[0] == expected &&
        updates.longs[0] == expected.toLong() && updates.doubles[0] == expected.toDouble() &&
        updates.objects[0] != null && updates.strings[0] == "a"
}

@WasmExport
fun updateSnapshot(field: Int): Int = transaction {
    when (field) {
        0 -> updates.integer
        1 -> updates.long.toInt()
        2 -> updates.double.toInt()
        3 -> updates.integers[0]
        4 -> updates.longs[0].toInt()
        5 -> updates.doubles[0].toInt()
        6 -> if (updates.objectValue != null) 1 else 0
        7 -> if (updates.stringValue == "a") 1 else 0
        8 -> if (updates.objects[0] != null) 1 else 0
        9 -> if (updates.strings[0] == "a") 1 else 0
        else -> -1
    }
}

@WasmExport
fun retainAliases() {
    transaction {
        retainedCounter = counter
        retainedUpdates = updates
    }
}

private var retainedCounter: Counter? = null
private var retainedUpdates: Updates? = null

@WasmExport
fun verifyRetainedAliases(): Boolean = transaction {
    retainedCounter === counter && retainedCounter!!.count == counter.count &&
        retainedUpdates === updates && retainedUpdates!!.integer == updates.integer
}

fun main() {}
