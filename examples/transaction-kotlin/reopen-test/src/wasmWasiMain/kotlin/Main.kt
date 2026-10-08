@file:OptIn(kotlin.wasm.ExperimentalWasmInterop::class)

import kotlin.wasm.WasmExport
import twasm.TxnClass
import twasm.TxnPersistent
import twasm.TxnGlobal
import twasm.TransactionAbortedException
import twasm.abortTransaction
import twasm.transaction

@TxnClass
class Account(var balance: Long) : BalanceView {
    override fun currentBalance(): Long = balance
}

interface BalanceView {
    fun currentBalance(): Long
}

fun balanceThroughInterface(account: BalanceView): Long = account.currentBalance()

class RetainedAliases(val first: Account, val second: Account)

@TxnClass
class Node(var value: Long, var next: Node? = null)

@TxnClass
class Bank(
    var alice: Account,
    var bob: Account,
    var mirror: Account? = null,
    var graph: Node? = null,
    var note: String = "fresh"
)

@TxnPersistent
var bank: Bank = Bank(Account(1_000L), Account(200L))

@TxnGlobal
var scratch: Account = Account(10L)

@TxnGlobal
var scratchAlias: Account = Account(5L)

@WasmExport
fun verifyVolatileInitialization(): Boolean = transaction {
    scratch.balance == 10L && scratchAlias.balance == 5L && scratchAlias !== bank.alice
}

@WasmExport
fun prepareVolatileGlobals(): Boolean {
    transaction {
        scratch.balance = 99L
        scratchAlias = bank.alice
    }
    return transaction {
        scratch.balance == 99L && scratchAlias === bank.alice
    }
}

@WasmExport
fun prepareReopen(): Boolean {
    transaction {
        bank.alice.balance -= 250L
        bank.bob.balance += 250L
        bank.mirror = bank.alice
        val first = Node(10L)
        val second = Node(20L, first)
        first.next = second
        bank.graph = first
        bank.note = "persisted"
    }
    return verifyReopen()
}

@WasmExport
fun verifyReopen(): Boolean = transaction {
    val graph = bank.graph!!
    bank.alice.balance == 750L && bank.bob.balance == 450L &&
        bank.mirror === bank.alice &&
        graph.next!!.next === graph && graph.value == 10L &&
        graph.next!!.value == 20L && bank.note == "persisted"
}

@WasmExport
fun continueAfterReopen(): Boolean {
    try {
        transaction {
            bank.alice.balance = 999L
            bank.graph!!.next = null
            bank.mirror = bank.bob
            abortTransaction(0)
        }
    } catch (_: TransactionAbortedException) {
    }
    if (!verifyReopen()) return false
    transaction {
        bank.mirror!!.balance -= 50L
        bank.bob.balance += 50L
        bank.graph!!.next!!.value += 1L
        bank.note = "reopened"
    }
    return verifyContinued()
}

@WasmExport
fun verifyRecoveredDispatch(): Boolean = transaction {
    balanceThroughInterface(bank.alice) == bank.alice.balance &&
        balanceThroughInterface(bank.bob) == bank.bob.balance &&
        balanceThroughInterface(bank.alice) + balanceThroughInterface(bank.bob) == 1_200L
}

@WasmExport
fun verifyRetainedAliases(): Boolean {
    val before = transaction { bank.alice.balance }
    val retained = transaction { RetainedAliases(bank.alice, bank.alice) }
    if (!transaction {
        retained.first === retained.second && retained.first === bank.alice
    }) return false
    try {
        transaction {
            retained.first.balance = before + 999L
            abortTransaction(7)
        }
    } catch (_: TransactionAbortedException) {
    }
    return transaction {
        bank.alice.balance == before && retained.second === bank.alice
    }
}

@WasmExport
fun verifyContinued(): Boolean = transaction {
    val graph = bank.graph!!
    bank.alice.balance == 700L && bank.bob.balance == 500L &&
        bank.mirror === bank.alice &&
        graph.next!!.next === graph && graph.next!!.value == 21L &&
        bank.note == "reopened"
}

fun main() {
    check(transaction { bank.alice.balance + bank.bob.balance == 1_200L })
}
