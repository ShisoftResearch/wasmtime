@file:OptIn(kotlin.wasm.ExperimentalWasmInterop::class)

import kotlin.wasm.WasmExport
import twasm.TxnClass
import twasm.TxnPersistent
import twasm.TransactionAbortedException
import twasm.abortTransaction
import twasm.transaction

@TxnClass
class Account(var balance: Long)

@TxnPersistent
var bank: Account = Account(1_000L)

@WasmExport
fun balance(): Long = transaction { bank.balance }

@WasmExport
fun withdraw(amount: Long): Long = transaction {
    bank.balance -= amount
    bank.balance
}

@WasmExport
fun verifyAbort(): Boolean {
    val original = transaction { bank }
    val before = balance()
    try {
        transaction {
            bank = Account(999L)
            abortTransaction()
        }
    } catch (_: TransactionAbortedException) {
    }
    return transaction { bank === original && bank.balance == before }
}

fun main() {
    check(transaction { bank.balance >= 0L })
}
