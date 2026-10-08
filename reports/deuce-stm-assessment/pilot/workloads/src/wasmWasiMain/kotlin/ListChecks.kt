@file:OptIn(kotlin.wasm.ExperimentalWasmInterop::class)

import kotlin.wasm.WasmExport
import twasm.TransactionAbortedException
import twasm.abortTransaction
import twasm.transaction

@WasmExport
fun linkedListOrdering(): Boolean {
    val first = transaction { Entry(Int.MIN_VALUE, Entry(Int.MAX_VALUE)) }
    val inserted = transaction {
        val values = intArrayOf(12, -7, 0, Int.MAX_VALUE - 1, Int.MIN_VALUE + 1, 5)
        var correct = true
        for (value in values) {
            correct = add(first, value) && correct
        }
        correct
    }
    val ordered = transaction {
        val expected = intArrayOf(Int.MIN_VALUE + 1, -7, 0, 5, 12, Int.MAX_VALUE - 1)
        var next = first.next!!
        var correct = true
        for (value in expected) {
            correct = (next.value == value) && correct
            next = next.next!!
        }
        correct && next.value == Int.MAX_VALUE && next.next == null
    }
    return inserted && ordered
}

@WasmExport
fun linkedListAbortInsert(): Boolean {
    val first = transaction { Entry(Int.MIN_VALUE, Entry(Int.MAX_VALUE)) }
    val original = transaction { first.next }
    var caught = false
    try {
        transaction {
            add(first, 7)
            abortTransaction(0)
        }
    } catch (_: TransactionAbortedException) {
        caught = true
    }
    val restored = transaction { !contains(first, 7) && first.next === original }
    val subsequent = transaction { add(first, 7) }
    return caught && restored && subsequent && transaction { contains(first, 7) }
}

@WasmExport
fun linkedListAbortRemove(): Boolean {
    val first = transaction { Entry(Int.MIN_VALUE, Entry(Int.MAX_VALUE)) }
    transaction { add(first, 7) }
    val original = transaction { first.next }
    var caught = false
    try {
        transaction {
            remove(first, 7)
            abortTransaction(9)
        }
    } catch (_: TransactionAbortedException) {
        caught = true
    }
    return caught && transaction { contains(first, 7) && first.next === original }
}

@WasmExport
fun linkedListModel(): Boolean {
    val first = transaction { Entry(Int.MIN_VALUE, Entry(Int.MAX_VALUE)) }
    var expected = 0
    var matched = true
    for (step in 0 until 180) {
        val index = (step * 17 + step / 7) % 31
        val value = index - 15
        val bit = 1 shl index
        val present = expected and bit != 0
        when (step % 3) {
            0 -> {
                val result = transaction { add(first, value) }
                matched = (result == !present) && matched
                expected = expected or bit
            }
            1 -> {
                val result = transaction { remove(first, value) }
                matched = (result == present) && matched
                expected = expected and bit.inv()
            }
            else -> {
                val result = transaction { contains(first, value) }
                matched = (result == present) && matched
            }
        }
    }
    val finalState = transaction {
        var next = first.next!!
        var correct = true
        for (index in 0 until 31) {
            if (expected and (1 shl index) != 0) {
                correct = (next.value == index - 15) && correct
                next = next.next!!
            }
        }
        correct && next.value == Int.MAX_VALUE && next.next == null
    }
    return matched && finalState
}
