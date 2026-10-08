@file:OptIn(kotlin.wasm.ExperimentalWasmInterop::class)

import kotlin.wasm.WasmExport
import twasm.TxnClass
import twasm.transaction

@TxnClass
class UpdateOwner {
    @TxnClass
    class Inner : UpdateState()
    val inner = Inner()
}

@TxnClass
class StaticUpdates : UpdateState() {
    val flags = arrayOf(BooleanArray(1))
}

private var sharedUpdates: StaticUpdates? = null
private var sharedInnerUpdates: UpdateOwner? = null

@WasmExport
fun staticArraysAdd(): Boolean {
    sharedUpdates = transaction { StaticUpdates() }
    transaction {
        incrementState(sharedUpdates!!)
        sharedUpdates!!.flags[0][0] = true
    }
    return transaction { stateIsOne(sharedUpdates!!) && sharedUpdates!!.flags[0][0] }
}

@WasmExport
fun staticArraysAddAndDec(): Boolean {
    sharedUpdates = transaction { StaticUpdates() }
    transaction {
        incrementState(sharedUpdates!!)
        decrementState(sharedUpdates!!)
    }
    return transaction { stateIsZero(sharedUpdates!!) }
}

@WasmExport
fun innerArraysAdd(): Boolean {
    val owner = transaction { UpdateOwner() }
    transaction { incrementState(owner.inner) }
    return transaction { stateIsOne(owner.inner) }
}

@WasmExport
fun innerArraysAddAndDec(): Boolean {
    val owner = transaction { UpdateOwner() }
    transaction {
        incrementState(owner.inner)
        decrementState(owner.inner)
    }
    return transaction { stateIsZero(owner.inner) }
}

@WasmExport
fun staticInnerArraysAdd(): Boolean {
    sharedInnerUpdates = transaction { UpdateOwner() }
    transaction { incrementState(sharedInnerUpdates!!.inner) }
    return transaction { stateIsOne(sharedInnerUpdates!!.inner) }
}

@WasmExport
fun staticInnerArraysAddAndDec(): Boolean {
    sharedInnerUpdates = transaction { UpdateOwner() }
    transaction {
        incrementState(sharedInnerUpdates!!.inner)
        decrementState(sharedInnerUpdates!!.inner)
    }
    return transaction { stateIsZero(sharedInnerUpdates!!.inner) }
}

interface ConstantInterface {
    companion object { const val VALUE = "value" }
}

class ConstantImplementation : ConstantInterface

@WasmExport
fun interfaceConstant(): Boolean {
    val instance = transaction { ConstantImplementation() }
    return transaction { instance is ConstantInterface && ConstantInterface.VALUE == "value" }
}

@TxnClass
class InheritedStatics(var inherited: Int = 0, var own: Int = 0)

private var inheritedStatics: InheritedStatics? = null

@WasmExport
fun staticInheritanceOriginalAssertions(): Boolean {
    inheritedStatics = transaction { InheritedStatics() }
    transaction { inheritedStatics!!.inherited = 2 }
    val first = transaction { inheritedStatics!!.inherited == 2 }
    transaction { inheritedStatics!!.inherited = 3 }
    val second = transaction { inheritedStatics!!.inherited == 3 }
    transaction { inheritedStatics!!.inherited = 3 }
    return first && second && transaction {
        inheritedStatics!!.inherited == 3 && inheritedStatics!!.own == 4
    }
}
