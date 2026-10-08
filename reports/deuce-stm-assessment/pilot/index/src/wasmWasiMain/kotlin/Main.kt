@file:OptIn(kotlin.wasm.ExperimentalWasmInterop::class)

import kotlin.wasm.WasmExport
import kotlin.wasm.WasmImport
import twasm.transaction

private const val ABSENT = 4294967296L

@WasmImport("deuce.oracle", "reset")
external fun oracleReset()
@WasmImport("deuce.oracle", "get")
external fun oracleGet(key: Int): Long
@WasmImport("deuce.oracle", "put")
external fun oraclePut(key: Int, value: Int)
@WasmImport("deuce.oracle", "put_if_absent")
external fun oraclePutIfAbsent(key: Int, value: Int): Long
@WasmImport("deuce.oracle", "remove")
external fun oracleRemove(key: Int): Int
@WasmImport("deuce.oracle", "next")
external fun oracleNext(after: Long, lower: Long, upper: Long): Long

class OrderedIndex {
    private val entries = mutableMapOf<Int, Int>()
    fun get(key: Int): Int? = entries[key]
    fun put(key: Int, value: Int) { entries[key] = value }
    fun putIfAbsent(key: Int, value: Int): Int? {
        val previous = entries[key]
        if (previous == null) entries[key] = value
        return previous
    }
    fun remove(key: Int): Boolean = entries.remove(key) != null
    fun keys(): List<Int> = entries.keys.sorted()
    fun range(lower: Int, upper: Int): List<Int> =
        keys().filter { it >= lower && it < upper }.map { entries[it]!! }
    fun values(): List<Int> = keys().map { entries[it]!! }
}

fun preparedIndex(): OrderedIndex {
    val index = OrderedIndex()
    for (key in 0 until 100) index.put(key, key * 2)
    for (key in 100 downTo 0 step 2) index.put(key, key)
    return index
}

@WasmExport
fun indexPut(): Boolean = transaction {
    val index = OrderedIndex()
    index.put(5, 10)
    index.put(10, 11)
    index.put(1, 12)
    index.put(7, 10)
    index.get(5) == 10 && index.get(10) == 11 && index.get(1) == 12 && index.get(7) == 10
}

@WasmExport
fun indexPutIfAbsent(): Boolean = transaction {
    val index = preparedIndex()
    val first = index.putIfAbsent(101, 111)
    val second = index.putIfAbsent(-101, 111)
    val third = index.putIfAbsent(10, 111)
    val fourth = index.putIfAbsent(-101, 222)
    first == null && second == null && third == 10 && fourth == 111 &&
        index.get(10) == 10 && index.get(-101) == 111
}

@WasmExport
fun indexGet(): Boolean = transaction {
    val index = preparedIndex()
    val empty = OrderedIndex()
    var correct = empty.get(4) == null && index.get(101) == null && index.get(-101) == null
    for (key in 0..100 step 2) correct = (index.get(key) == key) && correct
    for (key in 1..100 step 2) correct = (index.get(key) == key * 2) && correct
    correct
}

@WasmExport
fun indexRange(): Boolean = transaction {
    val index = preparedIndex()
    val empty = OrderedIndex()
    index.range(5, 9) == listOf(10, 6, 14, 8) && index.range(-5, 2) == listOf(0, 2) &&
        index.range(98, 120) == listOf(98, 198, 100) && index.range(110, 120).isEmpty() &&
        index.range(-120, -110).isEmpty() && empty.range(110, 120).isEmpty()
}

@WasmExport
fun indexRemove(): Boolean = transaction {
    val index = preparedIndex()
    val empty = OrderedIndex()
    var correct = !empty.remove(4) && !index.remove(200) && !index.remove(-20)
    for (key in intArrayOf(20, 50, 0, 100)) {
        val removed = index.remove(key)
        val repeated = index.remove(key)
        correct = removed && !repeated && index.get(key) == null && correct
    }
    correct
}

@WasmExport
fun indexIterator(): Boolean = transaction {
    val index = preparedIndex()
    val empty = OrderedIndex()
    var key = 0
    var correct = empty.values().isEmpty()
    for (value in index.values()) {
        correct = (value == if (key % 2 == 0) key else key * 2) && key <= 100 && correct
        key++
    }
    correct && key == 101
}

@WasmExport
fun indexRandom(): Boolean = transaction {
    oracleReset()
    val index = OrderedIndex()
    var seed = 812761
    var minimum = Int.MAX_VALUE
    var maximum = Int.MIN_VALUE
    var correct = true
    for (iteration in 0 until 10000) {
        seed = seed * 1664525 + 1013904223
        val key = seed
        correct = ((index.get(key)?.toLong() ?: ABSENT) == oracleGet(key)) && correct
        index.put(key, key)
        oraclePut(key, key)
        correct = (index.get(key) == key) && correct
        minimum = minOf(minimum, key)
        maximum = maxOf(maximum, key)
    }
    for (iteration in 0 until 10000) {
        seed = seed * 1664525 + 1013904223
        val key = seed
        val result = index.putIfAbsent(key, key)?.toLong() ?: ABSENT
        correct = (result == oraclePutIfAbsent(key, key)) && correct
    }
    var previous = Int.MIN_VALUE.toLong() - 1
    for (key in index.keys()) {
        val expected = oracleNext(previous, Int.MIN_VALUE.toLong(), Int.MAX_VALUE.toLong() + 1)
        correct = (key.toLong() == expected && key.toLong() > previous && index.get(key) == key) && correct
        previous = key.toLong()
    }
    correct = (oracleNext(previous, Int.MIN_VALUE.toLong(), Int.MAX_VALUE.toLong() + 1) == ABSENT) && correct
    val lower = minimum / 2
    val upper = maximum / 2
    previous = lower.toLong() - 1
    for (value in index.range(lower, upper)) {
        val expected = oracleNext(previous, lower.toLong(), upper.toLong())
        correct = (value.toLong() == expected) && correct
        previous = value.toLong()
    }
    correct = (oracleNext(previous, lower.toLong(), upper.toLong()) == ABSENT) && correct
    for (iteration in 0 until 10000) {
        seed = seed * 1664525 + 1013904223
        val key = seed
        val result = index.remove(key)
        correct = (result == (oracleRemove(key) == 1) && index.get(key) == null) && correct
    }
    correct
}

fun main() {}
