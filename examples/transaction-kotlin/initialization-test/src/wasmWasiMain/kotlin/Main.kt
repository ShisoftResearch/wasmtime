@file:OptIn(kotlin.wasm.ExperimentalWasmInterop::class)

import kotlin.wasm.WasmExport
import kotlin.wasm.WasmImport
import twasm.TxnClass
import twasm.TxnFunc
import twasm.TxnPersistent
import twasm.abortTransaction
import twasm.transaction

@TxnClass
class Account(var balance: Long)

@WasmImport("test", "abortInitialization")
external fun abortInitialization(): Boolean

@TxnFunc
fun initialAccount(): Account {
    val account = Account(123L)
    if (abortInitialization()) abortTransaction(0)
    return account
}

@TxnPersistent
var bank: Account = initialAccount()

@WasmExport
fun balance(): Long = transaction { bank.balance }

@WasmExport
fun globalAssignmentRollback(): Boolean {
    val original = transaction { bank }
    try {
        transaction {
            bank = Account(999L)
            abortTransaction()
        }
    } catch (_: twasm.TransactionAbortedException) {
    }
    val restored = transaction { bank }
    return original === restored && balance() == 123L
}

fun main() {
    check(balance() == 123L)
}
