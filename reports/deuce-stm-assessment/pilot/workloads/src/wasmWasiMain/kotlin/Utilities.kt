@file:OptIn(kotlin.wasm.ExperimentalWasmInterop::class)

import kotlin.wasm.WasmExport
import twasm.transaction

class MembershipFilter {
    private val words = IntArray(32)
    private fun setBit(index: Int) {
        words[index / 32] = words[index / 32] or (1 shl (index % 32))
    }
    private fun hasBit(index: Int): Boolean = words[index / 32] and (1 shl (index % 32)) != 0
    fun add(value: Int) {
        setBit(value and 1023)
        setBit((value ushr 16) and 1023)
    }
    fun contains(value: Int): Boolean =
        hasBit(value and 1023) && hasBit((value ushr 16) and 1023)
    fun clear() {
        for (index in words.indices) words[index] = 0
    }
}

@WasmExport
fun bloomContains(): Boolean = transaction {
    val filter = MembershipFilter()
    filter.add(34254354)
    filter.contains(34254354)
}

@WasmExport
fun bloomMissing(): Boolean = transaction {
    val filter = MembershipFilter()
    filter.add(34254354)
    !filter.contains(435646)
}

@WasmExport
fun bloomClear(): Boolean = transaction {
    val filter = MembershipFilter()
    filter.add(34254354)
    filter.clear()
    !filter.contains(34254354)
}

@WasmExport
fun bloomMany(): Boolean = transaction {
    val filter = MembershipFilter()
    var value = 0
    while (value < 1000000) {
        filter.add(value)
        value += 3
    }
    var correct = true
    value = 0
    while (value < 1000000) {
        correct = filter.contains(value) && correct
        value += 3
    }
    correct
}

fun matchesIgnore(patterns: String, name: String): Boolean {
    for (pattern in patterns.split(',')) {
        val prefix = pattern.trim().replace('.', '/').removeSuffix("/*")
        if (prefix == "*" || name == prefix || name.startsWith("$prefix/")) return true
    }
    return false
}

@WasmExport
fun ignoreAll(): Boolean = transaction { matchesIgnore("*", "java/lang/String") }

@WasmExport
fun ignoreJava(): Boolean = transaction { matchesIgnore("java", "java/lang/String") }

@WasmExport
fun ignoreJavaStar(): Boolean = transaction { matchesIgnore("java.*", "java/lang/String") }

@WasmExport
fun ignorePackage(): Boolean = transaction { matchesIgnore("java.lang", "java/lang/String") }

@WasmExport
fun ignoreClass(): Boolean = transaction { matchesIgnore("java.lang.String", "java/lang/String") }

@WasmExport
fun ignoreFewClasses(): Boolean = transaction {
    matchesIgnore("java.lang.*", "java/lang/String") && matchesIgnore("java.lang.*", "java/lang/Integer")
}

@WasmExport
fun ignoreFewPackages(): Boolean = transaction {
    matchesIgnore("java.lang.*,java.util.*", "java/lang/String") &&
        matchesIgnore("java.lang.*,java.util.*", "java/util/HashMap")
}

@WasmExport
fun ignorePackagesAndClasses(): Boolean = transaction {
    matchesIgnore("java.util.*,java.lang.String", "java/lang/String") &&
        matchesIgnore("java.util.*,java.lang.String", "java/util/HashMap")
}

@WasmExport
fun ignoreRedundantPatterns(): Boolean = transaction {
    matchesIgnore("java.lang.*,java.lang.String", "java/lang/String")
}

@WasmExport
fun ignoreOtherPackage(): Boolean = transaction { !matchesIgnore("java.lang", "java/util/HashMap") }

@WasmExport
fun ignoreOtherRoot(): Boolean = transaction { !matchesIgnore("java.*", "com/sun/HashMap") }

@WasmExport
fun ignoreOtherClass(): Boolean = transaction { !matchesIgnore("java.lang.String", "java/lang/Integer") }
