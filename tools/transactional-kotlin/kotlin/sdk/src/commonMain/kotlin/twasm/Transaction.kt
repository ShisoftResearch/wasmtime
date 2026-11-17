package twasm

@Target(AnnotationTarget.CLASS)
@Retention(AnnotationRetention.BINARY)
annotation class TxnClass

@Target(AnnotationTarget.FUNCTION)
@Retention(AnnotationRetention.BINARY)
annotation class TxnFunc

@Target(AnnotationTarget.PROPERTY)
@Retention(AnnotationRetention.BINARY)
annotation class TxnPersistent

@Target(AnnotationTarget.PROPERTY)
@Retention(AnnotationRetention.BINARY)
annotation class TxnGlobal

class TxRef<T> internal constructor(val value: T)

@Target(AnnotationTarget.CLASS)
@Retention(AnnotationRetention.BINARY)
annotation class TxCopyable

fun <T> make_txn_ref(value: T): TxRef<T> =
    TxRef(value)

fun <T> TxRef<T>.get(): T =
    value

expect inline fun abortTransaction(code: Int = 1)

/** A transaction block failed; [code] is what `abortTransaction` passed. */
class TransactionAbortedException(val code: Int = 1) :
    IllegalStateException("transaction aborted with code $code")

expect inline fun <T> transaction(block: () -> T): T

@Suppress("UNUSED_PARAMETER")
inline fun <reified T> root(name: String): T {
    error("twasm root marker was not lowered: $name")
}

@Suppress("UNUSED_PARAMETER")
inline fun <reified T> setRoot(name: String, value: T) {
    error("twasm setRoot marker was not lowered: $name")
}
