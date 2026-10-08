import groovy.json.JsonSlurper
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class TxnGlobalFrontendTest {
    @get:Rule
    val temporary = TemporaryFolder()

    private fun generate(source: String): Pair<String, Map<*, *>> {
        val sources = temporary.newFolder()
        sources.resolve("Main.kt").writeText(source)
        val metadata = temporary.newFile()
        metadata.writeText("""{"version":1,"module":"test","persistentTypes":[],"transactionFunctions":[],"roots":[]}""")
        val output = temporary.newFolder()
        TxnGlobalGenerator.generate(sources, metadata, output)
        return output.resolve("sources/Main.kt").readText() to
            (JsonSlurper().parse(output.resolve("twasm.kotlin.json")) as Map<*, *>)
    }

    @Test
    fun initializerBecomesGuardedStartupWithoutABackingField() {
        val (source, metadata) = generate("""
            import twasm.TxnPersistent
            @TxnPersistent
            var bank: Bank = Bank(Account(100), Account(200))
        """.trimIndent())
        assertFalse(source.contains("var bank: Bank ="))
        assertTrue(source.contains("get() = __txn_global_get_0()"))
        assertTrue(source.contains("if (!__txn_global_initialized_0())"))
        assertTrue(source.contains("__txn_global_set_0(Bank(Account(100), Account(200)))"))
        assertTrue(source.contains("fun __txn_global_initialize_0(): Unit = twasm.transaction"))
        assertEquals(1, (metadata["globals"] as List<*>).size)
    }

    @Test
    fun aliasesAndWildcardImportsAreRecognized() {
        for (import in listOf("import twasm.TxnPersistent as Global", "import twasm.*")) {
            val annotation = if (import.contains(" as ")) "Global" else "TxnPersistent"
            val (_, metadata) = generate("$import\n@$annotation\nvar bank: Bank = Bank()")
            assertEquals(1, (metadata["globals"] as List<*>).size)
        }
    }

    @Test
    fun fullyQualifiedPersistentAnnotationIsRecognized() {
        val (source, metadata) = generate("""
            @twasm.TxnClass
            class Bank
            @twasm.TxnPersistent
            var bank: Bank = Bank()
        """.trimIndent())
        assertTrue(source.contains("@twasm.TxnClass"))
        assertTrue(source.contains("get() = __txn_global_get_0()"))
        assertEquals(1, (metadata["globals"] as List<*>).size)
    }

    @Test
    fun sameTypeDeclarationsGetDistinctGeneratedBindings() {
        val (_, metadata) = generate("""
            import twasm.TxnPersistent
            @TxnPersistent var first: Bank = Bank()
            @TxnPersistent var second: Bank = Bank()
        """.trimIndent())
        val globals = metadata["globals"] as List<*>
        assertEquals(2, globals.size)
        assertNotEquals((globals[0] as Map<*, *>)["getter"], (globals[1] as Map<*, *>)["getter"])
    }

    @Test
    fun unsupportedDeclarationsFailClosed() {
        for (declaration in listOf(
            "@TxnPersistent val bank: Bank = Bank()",
            "@TxnPersistent var bank = Bank()",
            "@TxnPersistent lateinit var bank: Bank",
            "@TxnPersistent var bank: Bank? = null",
            "@TxnPersistent var amount: kotlin.Long = 1L",
            "@TxnPersistent(\"bank\") var bank: Bank = Bank()",
            "class Holder { @TxnPersistent var bank: Bank = Bank() }",
            "@TxnPersistent var bank: Bank = Bank(); get() = Bank()"
        )) {
            try {
                generate("import twasm.TxnPersistent\n$declaration")
                fail("Accepted unsupported declaration: $declaration")
            } catch (_: IllegalArgumentException) {
            }
        }
    }

    @Test
    fun mixedGlobalsCarryDistinctPersistenceFlags() {
        for (imports in listOf(
            "import twasm.TxnPersistent\nimport twasm.TxnGlobal",
            "import twasm.*",
            "import twasm.TxnPersistent as Durable\nimport twasm.TxnGlobal as Volatile"
        )) {
            val persistent = if (imports.contains(" as ")) "Durable" else "TxnPersistent"
            val volatile = if (imports.contains(" as ")) "Volatile" else "TxnGlobal"
            val (source, metadata) = generate("$imports\n@$persistent var bank: Bank = Bank()\n@$volatile var scratch: Bank = Bank()")
            val globals = metadata["globals"] as List<*>
            assertEquals(true, (globals[0] as Map<*, *>)["persistent"])
            assertEquals(false, (globals[1] as Map<*, *>)["persistent"])
            assertTrue(source.contains("__txn_global_set_1(Bank())"))
        }
    }

    @Test
    fun fullyQualifiedVolatileAnnotationIsRecognized() {
        val (_, metadata) = generate("@twasm.TxnGlobal var scratch: Bank = Bank()")
        assertEquals(false, ((metadata["globals"] as List<*>).single() as Map<*, *>)["persistent"])
    }

    @Test(expected = IllegalArgumentException::class)
    fun conflictingPersistenceAnnotationsAreRejected() {
        generate("import twasm.*\n@TxnPersistent @TxnGlobal var bank: Bank = Bank()")
    }
}
