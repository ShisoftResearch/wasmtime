@file:OptIn(kotlin.wasm.ExperimentalWasmInterop::class)

import kotlin.wasm.WasmExport
import twasm.TxnClass
import twasm.TxnFunc
import twasm.transaction

interface LedgerAccount {
    fun balance(): Int
    fun number(): String
    fun deposit(amount: Int)
    fun withdraw(amount: Int)
}

@TxnClass
class LedgerAccountImpl(private val accountNumber: String) : LedgerAccount {
    private var amount = 0
    override fun balance(): Int = amount
    override fun number(): String = accountNumber
    override fun deposit(amount: Int) { this.amount += amount }
    override fun withdraw(amount: Int) { this.amount -= amount }
}

@TxnClass
open class Payment(
    private val source: LedgerAccount,
    private val destination: LedgerAccount,
    private val amount: Int,
) {
    open fun execute() {
        source.withdraw(amount)
        destination.deposit(amount)
    }
}

@TxnClass
class TransactionalPayment(source: LedgerAccount, destination: LedgerAccount, amount: Int) :
    Payment(source, destination, amount) {
    override fun execute() { super.execute() }
}

@TxnFunc
fun executePayment(payment: Payment) {
    payment.execute()
}

@WasmExport
fun bankInterfaceTransfer(): Boolean {
    val source: LedgerAccount = transaction { LedgerAccountImpl("111") }
    val destination: LedgerAccount = transaction { LedgerAccountImpl("222") }
    val payment: Payment = transaction { TransactionalPayment(source, destination, 1000) }
    transaction { executePayment(payment) }
    return transaction {
        source.balance() == -1000 && destination.balance() == 1000 &&
            source.number() == "111" && destination.number() == "222"
    }
}
