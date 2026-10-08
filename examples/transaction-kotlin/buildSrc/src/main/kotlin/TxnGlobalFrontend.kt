import groovy.json.JsonOutput
import groovy.json.JsonSlurper
import org.gradle.api.DefaultTask
import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.tasks.InputDirectory
import org.gradle.api.tasks.InputFile
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.TaskAction
import org.gradle.api.tasks.Classpath
import org.gradle.workers.WorkAction
import org.gradle.workers.WorkParameters
import org.gradle.workers.WorkerExecutor
import javax.inject.Inject
import java.io.File
import org.jetbrains.kotlin.cli.jvm.compiler.EnvironmentConfigFiles
import org.jetbrains.kotlin.cli.jvm.compiler.KotlinCoreEnvironment
import org.jetbrains.kotlin.com.intellij.openapi.util.Disposer
import org.jetbrains.kotlin.com.intellij.psi.PsiErrorElement
import org.jetbrains.kotlin.com.intellij.psi.util.PsiTreeUtil
import org.jetbrains.kotlin.config.CompilerConfiguration
import org.jetbrains.kotlin.psi.KtProperty
import org.jetbrains.kotlin.psi.KtPsiFactory

abstract class TxnGlobalFrontend @Inject constructor(private val workers: WorkerExecutor) : DefaultTask() {
    @get:InputDirectory
    abstract val sources: DirectoryProperty

    @get:InputFile
    abstract val metadata: RegularFileProperty

    @get:OutputDirectory
    abstract val destination: DirectoryProperty

    @get:Classpath
    abstract val parserClasspath: ConfigurableFileCollection

    @TaskAction
    fun generate() {
        workers.classLoaderIsolation { classpath.from(parserClasspath) }
            .submit(TxnGlobalWork::class.java) {
                sources.set(this@TxnGlobalFrontend.sources)
                metadata.set(this@TxnGlobalFrontend.metadata)
                destination.set(this@TxnGlobalFrontend.destination)
            }
        workers.await()
    }
}

interface TxnGlobalParameters : WorkParameters {
    val sources: DirectoryProperty
    val metadata: RegularFileProperty
    val destination: DirectoryProperty
}

abstract class TxnGlobalWork : WorkAction<TxnGlobalParameters> {
    override fun execute() {
        TxnGlobalGenerator.generate(parameters.sources.get().asFile, parameters.metadata.get().asFile,
            parameters.destination.get().asFile)
    }
}

object TxnGlobalGenerator {
    @OptIn(org.jetbrains.kotlin.K1Deprecation::class, CompilerConfiguration.Internals::class)
    fun generate(sourceDirectory: File, metadata: File, outputDirectory: File) {
        outputDirectory.deleteRecursively()
        outputDirectory.mkdirs()
        val disposable = Disposer.newDisposable()
        try {
            val environment = KotlinCoreEnvironment.createForProduction(
                disposable, CompilerConfiguration(), EnvironmentConfigFiles.JVM_CONFIG_FILES
            )
            val factory = KtPsiFactory(environment.project, false)
            val bindings = mutableListOf<Map<String, Any>>()
            for (source in sourceDirectory.walkTopDown().filter { it.extension == "kt" }.sortedBy { it.relativeTo(sourceDirectory).path }) {
                val text = source.readText()
                val file = factory.createFile(source.name, text)
                require(PsiTreeUtil.collectElementsOfType(file, PsiErrorElement::class.java).isEmpty()) {
                    "Cannot parse Kotlin source ${source.path}"
                }
                val importedNames = mutableMapOf<String, Boolean>()
                for (directive in file.importDirectives) {
                    when (directive.importedFqName?.asString()) {
                        "twasm.TxnPersistent" -> importedNames[directive.aliasName ?: "TxnPersistent"] = true
                        "twasm.TxnGlobal" -> importedNames[directive.aliasName ?: "TxnGlobal"] = false
                        "twasm" -> if (directive.isAllUnder) {
                            importedNames["TxnPersistent"] = true
                            importedNames["TxnGlobal"] = false
                        }
                    }
                }
                val edits = mutableListOf<Triple<Int, Int, String>>()
                for (property in PsiTreeUtil.collectElementsOfType(file, KtProperty::class.java).sortedBy { it.textOffset }) {
                    val annotations = property.annotationEntries.mapNotNull { annotation ->
                        val persistent = when (annotation.typeReference?.text) {
                            "twasm.TxnPersistent" -> true
                            "twasm.TxnGlobal" -> false
                            else -> importedNames[annotation.shortName?.asString()]
                        }
                        persistent?.let { annotation to it }
                    }
                    if (annotations.isEmpty()) continue
                    require(annotations.size == 1) { "A property cannot be both @TxnPersistent and @TxnGlobal" }
                    val (annotation, persistent) = annotations.single()
                    val annotationName = if (persistent) "TxnPersistent" else "TxnGlobal"
                    require(property.parent == file && property.isVar && property.receiverTypeReference == null) {
                        "@$annotationName supports only top-level, non-extension var properties: ${property.name}"
                    }
                    require(annotation.valueArguments.isEmpty() && property.getter == null && property.setter == null && !property.hasDelegate()) {
                        "@$annotationName does not accept arguments, custom accessors, or delegates: ${property.name}"
                    }
                    val type = requireNotNull(property.typeReference) { "@$annotationName needs an explicit type: ${property.name}" }.text
                    require(type.matches(Regex("[A-Za-z_][A-Za-z_0-9.]*")) && type.substringAfterLast('.') !in setOf("Boolean", "Byte", "Short", "Char", "Int", "Long", "Float", "Double", "Unit")) {
                        "@$annotationName currently supports non-null reference types: ${property.name}"
                    }
                    val initializer = requireNotNull(property.initializer) { "@$annotationName needs an initializer: ${property.name}" }
                    val ordinal = bindings.size
                    val getter = "__txn_global_get_$ordinal"
                    val setter = "__txn_global_set_$ordinal"
                    val initialized = "__txn_global_initialized_$ordinal"
                    val prefix = text.substring(property.textRange.startOffset, property.typeReference!!.textRange.endOffset)
                    val replacement = "$prefix\n    get() = $getter()\n    set(value) { $setter(value) }\n\n" + """
                        private fun $getter(): $type = error("$annotationName getter was not lowered")

                        private fun $setter(value: $type) { error("$annotationName setter was not lowered") }

                        @OptIn(kotlin.wasm.ExperimentalWasmInterop::class)
                        @kotlin.wasm.WasmImport("twasm.global.initialized", "$ordinal")
                        private external fun $initialized(): Boolean

                        @OptIn(kotlin.wasm.ExperimentalWasmInterop::class)
                        @kotlin.wasm.WasmExport
                        fun __txn_global_initialize_$ordinal(): Unit = twasm.transaction {
                            if (!$initialized()) {
                                $setter(${initializer.text})
                            }
                        }

                        private val __txn_global_startup_$ordinal: Unit = __txn_global_initialize_$ordinal()
                    """.trimIndent()
                    edits.add(Triple(property.textRange.startOffset, property.textRange.endOffset, replacement))
                    bindings.add(mapOf("name" to "global.$ordinal", "type" to type, "nullable" to false,
                        "getter" to getter, "setter" to setter, "initialized" to ordinal.toString(), "persistent" to persistent))
                }
                val generated = StringBuilder(text)
                for ((start, end, replacement) in edits.asReversed()) generated.replace(start, end, replacement)
                val output = outputDirectory.resolve("sources/${source.relativeTo(sourceDirectory).path}")
                output.parentFile.mkdirs()
                output.writeText(generated.toString())
            }
            @Suppress("UNCHECKED_CAST")
            val manifest = JsonSlurper().parse(metadata) as MutableMap<String, Any>
            require("globals" !in manifest) { "TxnPersistent bindings must be generated, not hand-written" }
            manifest["globals"] = bindings
            outputDirectory.resolve("twasm.kotlin.json").writeText(JsonOutput.prettyPrint(JsonOutput.toJson(manifest)))
        } finally {
            Disposer.dispose(disposable)
        }
    }
}
