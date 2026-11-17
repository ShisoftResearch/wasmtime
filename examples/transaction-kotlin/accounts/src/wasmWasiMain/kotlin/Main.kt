@file:OptIn(kotlin.wasm.ExperimentalWasmInterop::class)

// A bank with any number of accounts, kept in a persistent list: the Kotlin
// counterpart of examples/transaction-rust/accounts, with the same exports.
//
// Every export is one transaction. A failed check aborts it, and nothing it
// staged takes effect. Wasm exports can't throw to the host, so an aborted
// export returns ABORTED and lastAbortCode() reports the code. `transfer`
// credits before it checks the debit, so an aborted transfer also tests that a
// partial update is rolled back.

import kotlin.wasm.WasmExport
import twasm.TransactionAbortedException
import twasm.TxnClass
import twasm.TxnPersistent
import twasm.abortTransaction
import twasm.transaction

const val INSUFFICIENT_FUNDS = 1
const val NO_SUCH_ACCOUNT = 2
const val REQUESTED = 3

/** Returned by an export whose transaction aborted. */
const val ABORTED = Long.MIN_VALUE

@TxnClass
class Account(var balance: Long)

@TxnClass
class Bank(val accounts: MutableList<Account>)

@TxnPersistent
var bank: Bank = Bank(mutableListOf())

// Ordinary memory, written only outside transactions.
var lastAbort = 0

@WasmExport
fun lastAbortCode(): Int = lastAbort

/** Opens an account and returns its id. */
@WasmExport
fun openAccount(initial: Long): Long {
    lastAbort = 0
    return try {
        transaction {
            val accounts = bank.accounts
            accounts.add(Account(initial))
            (accounts.size - 1).toLong()
        }
    } catch (aborted: TransactionAbortedException) {
        lastAbort = aborted.code
        ABORTED
    }
}

/** Opens an account, then aborts: the allocation and the add are discarded. */
@WasmExport
fun openAccountThenAbort(initial: Long): Long {
    lastAbort = 0
    return try {
        transaction {
            bank.accounts.add(Account(initial))
            abortTransaction(REQUESTED)
            0L
        }
    } catch (aborted: TransactionAbortedException) {
        lastAbort = aborted.code
        ABORTED
    }
}

@WasmExport
fun count(): Long = transaction { bank.accounts.size.toLong() }

@WasmExport
fun balance(id: Int): Long {
    lastAbort = 0
    return try {
        transaction {
            val accounts = bank.accounts
            if (id < 0 || id >= accounts.size) {
                abortTransaction(NO_SUCH_ACCOUNT)
                0L
            } else {
                accounts[id].balance
            }
        }
    } catch (aborted: TransactionAbortedException) {
        lastAbort = aborted.code
        ABORTED
    }
}

@WasmExport
fun total(): Long = transaction {
    var sum = 0L
    for (account in bank.accounts) {
        sum += account.balance
    }
    sum
}

@WasmExport
fun deposit(id: Int, amount: Long): Long {
    lastAbort = 0
    return try {
        transaction {
            val accounts = bank.accounts
            if (id < 0 || id >= accounts.size) {
                abortTransaction(NO_SUCH_ACCOUNT)
                0L
            } else {
                val account = accounts[id]
                account.balance += amount
                account.balance
            }
        }
    } catch (aborted: TransactionAbortedException) {
        lastAbort = aborted.code
        ABORTED
    }
}

@WasmExport
fun withdraw(id: Int, amount: Long): Long {
    lastAbort = 0
    return try {
        transaction {
            val accounts = bank.accounts
            if (id < 0 || id >= accounts.size) {
                abortTransaction(NO_SUCH_ACCOUNT)
                0L
            } else {
                val account = accounts[id]
                if (account.balance < amount) {
                    abortTransaction(INSUFFICIENT_FUNDS)
                }
                account.balance -= amount
                account.balance
            }
        }
    } catch (aborted: TransactionAbortedException) {
        lastAbort = aborted.code
        ABORTED
    }
}

/** Moves `amount` from `from` to `to`, crediting first. Returns 0. */
@WasmExport
fun transfer(from: Int, to: Int, amount: Long): Long {
    lastAbort = 0
    return try {
        transaction {
            val accounts = bank.accounts
            if (from < 0 || from >= accounts.size || to < 0 || to >= accounts.size) {
                abortTransaction(NO_SUCH_ACCOUNT)
            } else {
                accounts[to].balance += amount
                val source = accounts[from]
                if (source.balance < amount) {
                    abortTransaction(INSUFFICIENT_FUNDS)
                }
                source.balance -= amount
            }
            0L
        }
    } catch (aborted: TransactionAbortedException) {
        lastAbort = aborted.code
        ABORTED
    }
}

fun main() {}
