@file:OptIn(kotlin.wasm.ExperimentalWasmInterop::class)

import kotlin.wasm.WasmExport
import twasm.TxnClass
import twasm.TransactionAbortedException
import twasm.TxnFunc
import twasm.abortTransaction
import twasm.transaction

@TxnClass
class Fields(var zero: Int, var one: Int, var two: Int, var three: Int, var four: Int)

@TxnClass
class Account(var balance: Int)

@TxnClass
class Entry(val value: Int, var next: Entry? = null)

@TxnFunc
fun transfer(from: Account, to: Account, amount: Int) {
    from.balance -= amount
    to.balance += amount
}

@TxnFunc
fun add(first: Entry, value: Int): Boolean {
    var previous = first
    var next = previous.next!!
    while (next.value < value) {
        previous = next
        next = next.next!!
    }
    val added = next.value != value
    if (added) {
        previous.next = Entry(value, next)
    }
    return added
}

@TxnFunc
fun remove(first: Entry, value: Int): Boolean {
    var previous = first
    var next = previous.next!!
    while (next.value < value) {
        previous = next
        next = next.next!!
    }
    val removed = next.value == value
    if (removed) {
        previous.next = next.next
    }
    return removed
}

@TxnFunc
fun contains(first: Entry, value: Int): Boolean {
    var next = first.next!!
    while (next.value < value) {
        next = next.next!!
    }
    return next.value == value
}

@WasmExport
fun serialSingleRead(): Boolean {
    val fields = transaction { Fields(0, 1, 2, 3, 4) }
    return transaction { fields.one == 1 }
}

@WasmExport
fun serialMultiRead(): Boolean {
    val fields = transaction { Fields(0, 1, 2, 3, 4) }
    return transaction { fields.zero + fields.one + fields.two + fields.three + fields.four } == 10
}

@WasmExport
fun serialSingleWrite(): Boolean {
    val fields = transaction { Fields(0, 1, 2, 3, 4) }
    transaction { fields.zero = 10 }
    return transaction { fields.zero == 10 }
}

@WasmExport
fun serialMultiWrite(): Boolean {
    val fields = transaction { Fields(0, 1, 2, 3, 4) }
    transaction {
        fields.zero = 10
        fields.one = 10
        fields.two = 10
        fields.three = 10
        fields.four = 10
    }
    return transaction {
        fields.zero == 10 && fields.one == 10 && fields.two == 10 &&
            fields.three == 10 && fields.four == 10
    }
}

@WasmExport
fun bankTransfer(): Boolean {
    val from = transaction { Account(0) }
    val to = transaction { Account(0) }
    val alias = from
    transaction { transfer(from, to, 1000) }
    return transaction { from.balance == -1000 && to.balance == 1000 && alias === from }
}

@WasmExport
fun linkedListSet(): Boolean {
    val first = transaction { Entry(Int.MIN_VALUE, Entry(Int.MAX_VALUE)) }
    val inserted = transaction { add(first, 10) }
    val duplicate = transaction { add(first, 10) }
    val present = transaction { contains(first, 10) }
    val captured = transaction { first.next }
    val removed = transaction { remove(first, 10) }
    val missing = transaction { contains(first, 10) }
    val repeated = transaction { remove(first, 10) }
    val detached = transaction { captured!!.value == 10 && first.next !== captured }
    return inserted && !duplicate && present && removed && !missing && !repeated && detached
}

@WasmExport
fun explicitAbortRollback(): Boolean {
    val account = transaction { Account(0) }
    var caught = false
    try {
        transaction {
            account.balance = 99
            abortTransaction(0)
        }
    } catch (_: TransactionAbortedException) {
        caught = true
    }
    return caught && transaction { account.balance == 0 }
}

fun main() {}
