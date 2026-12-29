import android.util.Base64
import android.util.Log
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import io.github.shirabenetwork.kanade.KanadeClient
import io.github.shirabenetwork.kanade.KanadeConfig
import io.github.shirabenetwork.kanade.KanadeError
import io.github.shirabenetwork.kanade.KanadeException
import io.github.shirabenetwork.kanade.KanadeLogLevel
import io.github.shirabenetwork.kanade.KanadeServer
import io.github.shirabenetwork.kanade.KanadeSocks5
import java.io.File
import java.net.InetSocketAddress
import java.net.Proxy
import java.net.URL
import java.security.MessageDigest
import kotlin.concurrent.thread
import org.junit.Assert.assertEquals
import org.junit.Assert.fail
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith

/** What an app does with the package. scripts/android.sh passes the settings. */
@RunWith(AndroidJUnit4::class)
class ClientTest {
    private val arguments = InstrumentationRegistry.getArguments()
    private val cache = InstrumentationRegistry.getInstrumentation().targetContext.cacheDir

    private fun get(name: String) = checkNotNull(arguments.getString(name)) { "no $name" }

    @Before
    fun log() = KanadeClient.setLog(KanadeLogLevel.DEBUG) { _, message -> Log.i("kanade", message) }

    private fun config(password: String = get("KANADE_PASSWORD")) = KanadeConfig(
        server = KanadeServer(
            name = get("KANADE_SERVER"),
            username = get("KANADE_USERNAME"),
            password = password,
            port = get("KANADE_PORT").toInt(),
            ip = get("KANADE_IP"),
            ca = File(cache, "ca.pem").apply { writeBytes(Base64.decode(get("KANADE_CA_BASE64"), Base64.DEFAULT)) },
        ),
        socks5 = listOf(KanadeSocks5()),
    )

    @Test
    fun downloadsThroughTheProxyAndStartsAgain() = repeat(5) {
        KanadeClient.start(config(), timeoutMillis = 20_000).use { client ->
            val proxy = Proxy(Proxy.Type.SOCKS, InetSocketAddress("127.0.0.1", client.socks5Port()))
            val data = URL(get("KANADE_TEST_URL")).openConnection(proxy).getInputStream().use { it.readBytes() }
            val digest = MessageDigest.getInstance("SHA-256").digest(data)
            assertEquals(get("KANADE_TEST_SHA256"), digest.joinToString("") { "%02x".format(it) })
        }
    }

    @Test
    fun saysWhatIsWrong() {
        for ((config, error) in listOf(
            KanadeConfig() to KanadeError.CONFIG,
            KanadeConfig(link = "kanade://nobody") to KanadeError.CONFIG,
            config(password = "a\u0000b") to KanadeError.ARGUMENT,
            config(password = "wrong \uD83C\uDFB9") to KanadeError.REFUSED,
        )) {
            try {
                KanadeClient.start(config, 20_000).close()
                fail("no $error")
            } catch (e: KanadeException) {
                assertEquals(error, e.error)
            }
        }
    }

    @Test
    fun stopsWhileInUse() {
        val client = KanadeClient.start(config(), 20_000)
        val checks = List(8) {
            thread {
                try {
                    while (true) client.check(5_000)
                } catch (_: IllegalStateException) {
                }
            }
        }
        Thread.sleep(200)
        client.close()
        client.close()
        checks.forEach { it.join() }
    }
}
