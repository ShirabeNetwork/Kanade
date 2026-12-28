// A SOCKS5 proxy on a free port until you press Enter. The settings come from
// the environment, see ffi/c/examples/example.c.
import io.github.shirabenetwork.kanade.KanadeClient
import io.github.shirabenetwork.kanade.KanadeConfig
import io.github.shirabenetwork.kanade.KanadeError
import io.github.shirabenetwork.kanade.KanadeException
import io.github.shirabenetwork.kanade.KanadeLogLevel
import io.github.shirabenetwork.kanade.KanadeServer
import io.github.shirabenetwork.kanade.KanadeSocks5
import java.io.File
import kotlin.concurrent.thread

fun config(
    password: String = System.getenv("KANADE_PASSWORD") ?: "",
    ip: String? = System.getenv("KANADE_IP"),
) = KanadeConfig(
    server = KanadeServer(
        name = System.getenv("KANADE_SERVER") ?: "",
        username = System.getenv("KANADE_USERNAME") ?: "",
        password = password,
        port = System.getenv("KANADE_PORT")?.toInt() ?: 443,
        ip = ip,
        ca = System.getenv("KANADE_CA")?.let(::File),
    ),
    libcronet = System.getenv("KANADE_LIBCRONET")?.let(::File),
    socks5 = listOf(KanadeSocks5()),
)

fun main(arguments: Array<String>) {
    KanadeClient.setLog(KanadeLogLevel.INFO) { level, message -> System.err.println("[$level] $message") }
    if (arguments.contentEquals(arrayOf("errors"))) {
        errors()
        return
    }
    KanadeClient.start(config(), timeoutMillis = 10_000).use { client ->
        println("SOCKS5 on 127.0.0.1:${client.socks5Port()}")
        readlnOrNull()
    }
    println("stopped")
}

/** For scripts/ffi.py. */
fun errors() {
    fun expect(error: KanadeError, config: KanadeConfig) {
        try {
            KanadeClient.start(config, 10_000).close()
        } catch (e: KanadeException) {
            check(e.error == error) { "${e.error} instead of $error" }
            println("$error: ${e.message}")
            return
        }
        throw IllegalStateException("no $error")
    }
    expect(KanadeError.CONFIG, KanadeConfig())
    expect(KanadeError.CONFIG, KanadeConfig(file = File("nowhere.toml")))
    expect(KanadeError.CONFIG, KanadeConfig(link = "kanade://nobody"))
    expect(KanadeError.ARGUMENT, config(ip = "a.example"))
    expect(KanadeError.ARGUMENT, config(password = "a\u0000b"))
    expect(KanadeError.REFUSED, config(password = "wrong \uD83C\uDFB9"))

    // Checks run while it ends.
    val client = KanadeClient.start(config(), 10_000)
    val checks = List(8) {
        thread {
            try {
                while (true) client.check(5_000)
            } catch (_: IllegalStateException) {
            }
        }
    }
    Thread.sleep(100)
    client.close()
    client.close()
    checks.forEach { it.join() }
}
