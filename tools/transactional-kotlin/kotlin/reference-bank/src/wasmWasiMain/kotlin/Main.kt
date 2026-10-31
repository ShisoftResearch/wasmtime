@file:OptIn(kotlin.wasm.ExperimentalWasmInterop::class)

import kotlin.wasm.WasmExport
import twasm.TxnClass
import twasm.TxnGlobal
import twasm.TxnFunc
import twasm.abortTransaction
import twasm.transaction

@TxnClass
class Account(var balance: Long)

@TxnGlobal
var bank: Account = Account(1_000L)

@TxnGlobal
var remembered: Account = bank

fun readWithBlock(): Long = transaction { bank.balance }

@WasmExport
@TxnFunc
fun balance(): Long = readWithBlock()

@WasmExport
@TxnFunc
fun withdraw(amount: Long): Long {
    bank.balance -= amount
    return bank.balance
}

@WasmExport
@TxnFunc
fun abortReplacement() {
    bank = Account(999L)
    abortTransaction(0)
}

@WasmExport
@TxnFunc
fun abortFieldWrite() {
    bank.balance = 999L
    abortTransaction(7)
}

@WasmExport
@TxnFunc
fun verifyIdentity(): Boolean = bank === remembered

@WasmExport
@TxnFunc
fun verifyEntropy(): Boolean {
    kotlin.random.Random.nextInt()
    return true
}

@WasmExport
@TxnFunc
fun verifyStrings(): Boolean {
    val text = bank.balance.toString()
    return text.length == 3 && text[0] == '8' && text == "850"
}

@TxnFunc
fun main() {
    check(balance() == 1_000L)
}
