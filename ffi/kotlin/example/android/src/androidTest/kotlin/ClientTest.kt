import android.util.Base64
import android.util.Log
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import io.github.shirabenetwork.kanade.KanadeClient
import io.github.shirabenetwork.kanade.KanadeConfig
import io.github.shirabenetwork.kanade.KanadeError
import io.github.shirabenetwork.kanade.KanadeException
import io.github.shirabenetwork.kanade.KanadeForward
import io.github.shirabenetwork.kanade.KanadeLimits
import io.github.shirabenetwork.kanade.KanadeLogLevel
import io.github.shirabenetwork.kanade.KanadeServer
import io.github.shirabenetwork.kanade.KanadeSocks5
import java.io.File
import java.net.InetSocketAddress
import java.net.Proxy
import java.net.Socket
import java.net.SocketException
import java.net.URL
import java.security.MessageDigest
import kotlin.concurrent.thread
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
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

    private fun config(
        password: String = get("KANADE_PASSWORD"),
        limits: KanadeLimits = KanadeLimits(),
    ) = KanadeConfig(
        server = KanadeServer(
            name = get("KANADE_SERVER"),
            username = get("KANADE_USERNAME"),
            password = password,
            port = get("KANADE_PORT").toInt(),
            ip = get("KANADE_IP"),
            ca = File(cache, "ca.pem").apply { writeBytes(Base64.decode(get("KANADE_CA_BASE64"), Base64.DEFAULT)) },
        ),
        socks5 = listOf(KanadeSocks5()),
        forward = listOf(KanadeForward(URL(get("KANADE_TEST_URL")).authority)),
        limits = limits,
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
            config(limits = KanadeLimits(memory = 1000)) to KanadeError.ARGUMENT,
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
    fun releasesWhatIsOpen() {
        val limits = KanadeLimits(connections = 100, idleTimeoutMillis = 300_000, memory = 4L shl 30)
        KanadeClient.start(config(limits = limits), 20_000).use { client ->
            // The start of answers that are larger than all buffers.
            val open = List(3) {
                Socket("127.0.0.1", client.forwardPort()).apply {
                    soTimeout = 20_000
                    getOutputStream().write("GET / HTTP/1.0\r\n\r\n".toByteArray())
                    assertTrue(getInputStream().read() >= 0)
                }
            }
            val stats = client.stats()
            Log.i("kanade", "$stats")
            assertEquals(3, stats.connections)
            assertEquals(4L shl 30, stats.memoryLimit)
            assertTrue("$stats", stats.memory > 0 && stats.buffered > 0 && stats.received > 0 && stats.sent > 0)
            assertEquals(0, client.release(quietMillis = 60_000))
            assertEquals(3, client.release())
            assertEquals(0, client.stats().connections)
            assertEquals(3, client.stats().closed)
            for (socket in open) {
                try {
                    socket.use { it.getInputStream().readBytes() }
                    fail("an answer that was cut looks complete")
                } catch (_: SocketException) {
                }
            }
            client.check(5_000)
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
