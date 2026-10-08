@file:OptIn(kotlin.wasm.ExperimentalWasmInterop::class)

import kotlin.wasm.WasmExport
import twasm.TxnClass
import twasm.TxnFunc
import twasm.transaction

@TxnClass
open class ParentFields(var inherited: Int = 0)

@TxnClass
class ChildFields(var own: Int = 0) : ParentFields()

@TxnFunc
fun writeParent(parent: ParentFields) {
    parent.inherited = 2
}

@TxnFunc
fun writeChild(child: ChildFields) {
    child.inherited = 3
    child.own = 4
}

@WasmExport
fun inheritedFields(): Boolean {
    val child = transaction { ChildFields() }
    val parent: ParentFields = child
    transaction { writeParent(parent) }
    val first = transaction { child.inherited == 2 }
    transaction { writeChild(child) }
    return first && transaction { parent === child && child.inherited == 3 && child.own == 4 }
}

enum class Choice { FIRST, SECOND }

@TxnClass
class EnumState(var choice: Choice = Choice.FIRST)

@WasmExport
fun enumSwitch(): Boolean {
    val state = transaction { EnumState() }
    val first = transaction {
        when (state.choice) {
            Choice.FIRST -> 1
            Choice.SECOND -> 2
        }
    }
    transaction { state.choice = Choice.SECOND }
    val second = transaction {
        when (state.choice) {
            Choice.FIRST -> 1
            Choice.SECOND -> 2
        }
    }
    return first == 1 && second == 2
}

@TxnClass
class PrivateOuter {
    private inner class Inner(var value: Any?) {
        fun owner(): PrivateOuter = this@PrivateOuter
    }
    private var nested: Inner? = null

    fun initialize(value: Any) {
        nested = Inner(value)
    }

    fun read(): Any? = nested?.value
    fun owner(): PrivateOuter? = nested?.owner()
}

@WasmExport
fun privateInnerConstruction(): Boolean {
    val outer = transaction { PrivateOuter() }
    return transaction { outer.read() == null }
}

@WasmExport
fun privateInnerAccess(): Boolean {
    val outer = transaction { PrivateOuter() }
    val token = transaction { Any() }
    transaction { outer.initialize(token) }
    return transaction { outer.read() === token && outer.owner() === outer }
}

@TxnClass
class StaticState(var total: Int = 3, val constant: Int = 6)

private var staticFields: Fields? = null
private var staticState: StaticState? = null

@WasmExport
fun staticSingleRead(): Boolean {
    staticFields = transaction { Fields(0, 1, 2, 3, 4) }
    return transaction { staticFields!!.one == 1 }
}

@WasmExport
fun staticMultiRead(): Boolean {
    staticFields = transaction { Fields(0, 1, 2, 3, 4) }
    return transaction {
        val fields = staticFields!!
        fields.zero + fields.one + fields.two + fields.three + fields.four
    } == 10
}

@WasmExport
fun staticSingleWrite(): Boolean {
    staticFields = transaction { Fields(0, 1, 2, 3, 4) }
    transaction { staticFields!!.zero = 10 }
    return transaction { staticFields!!.zero == 10 }
}

@WasmExport
fun staticMultiWrite(): Boolean {
    staticFields = transaction { Fields(0, 1, 2, 3, 4) }
    transaction {
        val fields = staticFields!!
        fields.zero = 10
        fields.one = 10
        fields.two = 10
        fields.three = 10
        fields.four = 10
    }
    return transaction {
        val fields = staticFields!!
        fields.zero == 10 && fields.one == 10 && fields.two == 10 &&
            fields.three == 10 && fields.four == 10
    }
}

@WasmExport
fun staticBlock(): Boolean {
    staticState = transaction { StaticState() }
    transaction {
        val local = 10
        staticState!!.total += 5 + staticState!!.constant + local
    }
    return transaction { staticState!!.total == 24 && staticState!!.constant == 6 }
}
