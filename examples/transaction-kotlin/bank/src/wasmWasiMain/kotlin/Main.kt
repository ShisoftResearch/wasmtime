@file:OptIn(kotlin.wasm.ExperimentalWasmInterop::class)

import kotlin.wasm.WasmExport
import twasm.TxnClass
import twasm.TxnFunc
import twasm.TxnPersistent
import twasm.TxCopyable
import twasm.TransactionAbortedException
import twasm.abortTransaction
import twasm.transaction

@TxnClass
class Account(var balance: Long)

@TxCopyable
class TransferNote(var text: String)

@TxnClass
class Node(var value: Long, var next: Node? = null)

@TxnClass
class Bank(
    var alice: Account,
    var bob: Account,
    var note: String
)

@TxnPersistent
var bank: Bank = Bank(Account(1_000), Account(200), "initial")

@TxnFunc
fun transfer(bank: Bank, fromAlice: Boolean, amount: Long, note: String) {
    if (fromAlice) {
        bank.alice.balance -= amount
        bank.bob.balance += amount
    } else {
        bank.bob.balance -= amount
        bank.alice.balance += amount
    }
    bank.note = note
}

@TxnFunc
fun installFreshBank(alice: Long, bob: Long, note: String) {
    bank = Bank(Account(alice), Account(bob), note)
}

@WasmExport
fun permissionExample(): Boolean {
    var withdraw_amount = 0L
    var x: Account? = null
    transaction {
        val note = "this is a note"
        installFreshBank(1_000, 200, note)
        transfer(bank, true, 100, note)
        x = bank.alice
        withdraw_amount = bank.alice.balance
    }

    var z: Account? = null
    transaction {
        z = x
        z!!.balance -= withdraw_amount
    }

    try {
        transaction {
            withdraw_amount = 999
            x = null
            abortTransaction()
        }
        return false
    } catch (_: TransactionAbortedException) {
    }

    var observed_balance = -1L
    transaction {
        observed_balance = x!!.balance
    }
    return withdraw_amount == 900L && x === z && observed_balance == 0L
}

@WasmExport
fun valueExample(): Boolean {
    val scalar: Long = transaction { 42L }
    val withdrawAmount: Long = transaction { bank.alice.balance }
    val account: Account = transaction { Account(42) }
    val alias: Account = transaction { account }
    val observed: Long = transaction {
        account.balance += 1
        account.balance
    }
    val nullable: Account? = transaction { null }
    val boolean: Boolean = transaction { true }
    val decimal: Double = transaction { 1.5 }
    val float: Float = transaction { 2.5f }
    val byte: Byte = transaction { (-1).toByte() }
    val short: Short = transaction { (-2).toShort() }
    val char: Char = transaction { '\uFFFF' }
    val text: String = transaction { "result" }
    val textLength: Int = transaction { text.length }
    val array: IntArray = transaction { intArrayOf(1, 2, 3) }
    val element: Int = transaction { array[1] }
    val unit: Unit = transaction { }

    var restored = 7L
    try {
        transaction<Long> {
            restored = 999L
            abortTransaction(0)
            123L
        }
        return false
    } catch (_: TransactionAbortedException) {
    }
    return scalar == 42L && withdrawAmount == 0L && account === alias &&
        observed == 43L && nullable == null && boolean && decimal == 1.5 &&
        float == 2.5f && byte == (-1).toByte() && short == (-2).toShort() &&
        char == '\uFFFF' && textLength == 6 && element == 2 &&
        unit === Unit && restored == 7L
}

@WasmExport
fun implicitReferenceExample(): Boolean {
    val captured = "captured note"
    val wrapper = TransferNote(captured)
    val alias = wrapper
    transaction {
        transfer(bank, true, 0L, wrapper.text)
    }
    val committed = transaction { bank.note }

    try {
        transaction {
            bank.note = "discarded note"
            abortTransaction()
        }
    } catch (_: TransactionAbortedException) {
    }

    val restored = transaction { bank.note }
    val stillAliased = transaction { wrapper.text === alias.text && alias.text === bank.note }
    val original = transaction { bank }
    val replacement = Bank(Account(123L), Account(456L), captured)
    transaction { bank = replacement }
    val rootAlias = transaction { bank }
    transaction { bank = original }
    return committed === captured && restored === captured && stillAliased && rootAlias === replacement
}

@WasmExport
fun permissionIdentityGraphExample(): Boolean {
    var child: Node? = null
    val root = transaction {
        val parent = Node(10L)
        child = Node(20L, parent)
        parent.next = child
        parent
    }
    val alias = root
    val references = transaction { arrayOf(root, child!!, child) }
    val originalChild = child
    var snapshot = 10L
    try {
        transaction {
            root.value = 99L
            root.next = null
            child = Node(77L)
            references[0] = child
            snapshot = 99L
            abortTransaction(0)
        }
    } catch (_: TransactionAbortedException) {
    }
    val rolledBack = transaction {
        root === alias && root.next === child && child === originalChild &&
            child!!.next === root && references[0] === root &&
            references[1] === child && references[1] === references[2] &&
            root.value == 10L && child.value == 20L
    }
    transaction { alias.value += 1L }
    val observed = transaction { references[0].value }
    return rolledBack && snapshot == 10L && observed == 11L
}

@WasmExport
fun successfulDetachExample(): Boolean {
    var x: Node? = null
    var originalChild: Node? = null
    transaction {
        x = Node(10L)
        originalChild = Node(20L, x)
        x!!.next = originalChild
    }
    val alias = x
    var z: Node? = null
    var withdrawAmount = 0L
    transaction {
        z = x!!.next
        withdrawAmount = z!!.value
        x!!.next = null
    }
    if (z == null || z !== originalChild || x !== alias || withdrawAmount != 20L) {
        return false
    }
    val detached = transaction { x!!.next == null && z!!.next === x }
    transaction {
        z!!.value += 1L
    }
    val observed = transaction { z!!.value }
    transaction {
        x!!.next = z
    }
    val reattached = transaction { alias!!.next === z && z!!.next === alias }
    return detached && observed == 21L && withdrawAmount == 20L && reattached
}

fun main() {
    check(transaction { bank.alice.balance == 1_000L && bank.bob.balance == 200L })
    check(permissionExample())
    check(valueExample())
    check(implicitReferenceExample())
    check(permissionIdentityGraphExample())
    check(successfulDetachExample())
}
