@file:OptIn(kotlin.wasm.ExperimentalWasmInterop::class)

import kotlin.wasm.WasmExport
import twasm.TxnClass
import twasm.TransactionAbortedException
import twasm.TxnFunc
import twasm.abortTransaction
import twasm.transaction

@TxnClass
open class UpdateState {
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

@TxnFunc
fun incrementState(state: UpdateState) {
    state.integer++
    state.long++
    state.double++
    state.objectValue = Any()
    state.stringValue = "a"
    state.integers[0]++
    state.longs[0]++
    state.doubles[0]++
    state.objects[0] = Any()
    state.strings[0] = "a"
}

@TxnFunc
fun decrementState(state: UpdateState) {
    state.integer--
    state.long--
    state.double--
    state.objectValue = null
    state.stringValue = null
    state.integers[0]--
    state.longs[0]--
    state.doubles[0]--
    state.objects[0] = null
    state.strings[0] = null
}

@TxnFunc
fun stateIsOne(state: UpdateState): Boolean =
    state.integer == 1 && state.long == 1L && state.double == 1.0 &&
        state.objectValue != null && state.stringValue == "a" &&
        state.integers[0] == 1 && state.longs[0] == 1L && state.doubles[0] == 1.0 &&
        state.objects[0] != null && state.strings[0] == "a"

@TxnFunc
fun stateIsZero(state: UpdateState): Boolean =
    state.integer == 0 && state.long == 0L && state.double == 0.0 &&
        state.objectValue == null && state.stringValue == null &&
        state.integers[0] == 0 && state.longs[0] == 0L && state.doubles[0] == 0.0 &&
        state.objects[0] == null && state.strings[0] == null

@WasmExport
fun arraysSimpleAdd(): Boolean {
    val state = transaction { UpdateState() }
    transaction { incrementState(state) }
    return transaction {
        state.integer == 1 && state.long == 1L && state.double == 1.0 &&
            state.objectValue != null && state.stringValue == "a" &&
            state.integers[0] == 1 && state.longs[0] == 1L && state.doubles[0] == 1.0 &&
            state.objects[0] != null && state.strings[0] == "a"
    }
}

@WasmExport
fun arraysAddAndDec(): Boolean {
    val state = transaction { UpdateState() }
    transaction {
        incrementState(state)
        decrementState(state)
    }
    return transaction { stateIsZero(state) }
}

@WasmExport
fun arraysAbortRollback(): Boolean {
    val state = transaction { UpdateState() }
    var caught = false
    try {
        transaction {
            incrementState(state)
            abortTransaction(7)
        }
    } catch (_: TransactionAbortedException) {
        caught = true
    }
    return caught && transaction { stateIsZero(state) }
}

@WasmExport
fun arraysAliasEscape(): Boolean {
    val state = transaction { UpdateState() }
    val integers = transaction { state.integers }
    val objects = transaction { state.objects }
    val token = transaction { Any() }
    transaction {
        integers[0] = 41
        objects[0] = token
    }
    val visible = transaction {
        integers === state.integers && objects === state.objects &&
            state.integers[0] == 41 && state.objects[0] === token
    }
    val detached = transaction {
        val result = state.objects[0]
        state.objects[0] = null
        result
    }
    return visible && transaction { detached === token && state.objects[0] == null }
}
