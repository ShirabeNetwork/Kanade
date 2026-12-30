import android.util.Base64
import android.util.Log
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import io.github.shirabenetwork.kanade.KanadeClient
import io.github.shirabenetwork.kanade.KanadeError
import io.github.shirabenetwork.kanade.KanadeException
import io.github.shirabenetwork.kanade.KanadeGateway
import io.github.shirabenetwork.kanade.KanadeInbounds
import io.github.shirabenetwork.kanade.KanadeLimits
import io.github.shirabenetwork.kanade.KanadeLogLevel
import io.github.shirabenetwork.kanade.KanadePrivateNet
import io.github.shirabenetwork.kanade.KanadeServer
import java.io.File
import java.io.IOException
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

    private fun builder(password: String = get("KANADE_PASSWORD")) = KanadeClient.Builder().server(
        KanadeServer(
            name = get("KANADE_SERVER"),
            username = get("KANADE_USERNAME"),
            password = password,
            port = get("KANADE_PORT").toInt(),
            ip = get("KANADE_IP"),
            ca = File(cache, "ca.pem").apply { writeBytes(Base64.decode(get("KANADE_CA_BASE64"), Base64.DEFAULT)) },
        ),
    )

    private fun inbounds() = KanadeInbounds().socks5().forward(URL(get("KANADE_TEST_URL")).authority)

    private fun download(url: String, proxy: Proxy = Proxy.NO_PROXY): String {
        val data = URL(url).openConnection(proxy).getInputStream().use { it.readBytes() }
        return MessageDigest.getInstance("SHA-256").digest(data).joinToString("") { "%02x".format(it) }
    }

    @Test
    fun downloadsThroughTheProxyAndStartsAgain() = repeat(5) {
        builder().proxy(inbounds()).start(timeoutMillis = 20_000).use { client ->
            val proxy = Proxy(Proxy.Type.SOCKS, InetSocketAddress("127.0.0.1", client.socks5Port()))
            assertEquals(get("KANADE_TEST_SHA256"), download(get("KANADE_TEST_URL"), proxy))
        }
    }

    @Test
    fun visitsAPrivateNetwork() {
        // As this phone sees the website.
        val website = "${get("KANADE_IP")}:${URL(get("KANADE_TEST_URL")).port}"
        val home = KanadePrivateNet.newDeviceKey()
        val laptop = KanadePrivateNet.newDeviceKey()
        val gateway = KanadeGateway("home").visitor("laptop", KanadePrivateNet.publicKey(laptop), "tcp://$website")
        val inside = KanadeInbounds().forward(website)
        builder().privateNet(KanadePrivateNet(home).gateway(gateway)).start(20_000).use {
            builder()
                .proxy(KanadeInbounds().socks5())
                .privateNet(KanadePrivateNet(laptop).network("home", KanadePrivateNet.publicKey(home), inside))
                .start(20_000)
                .use { visitor ->
                    assertTrue(visitor.socks5Port() != 0)
                    assertEquals(0, visitor.forwardPort())
                    assertEquals(0, visitor.socks5Port(network = "home"))
                    val url = "http://127.0.0.1:${visitor.forwardPort(network = "home")}/"
                    // The gateway tells the server that it is there after it has started.
                    var digest: String? = null
                    repeat(100) {
                        if (digest == null) {
                            digest = try {
                                download(url)
                            } catch (_: IOException) {
                                Thread.sleep(100)
                                null
                            }
                        }
                    }
                    assertEquals(get("KANADE_TEST_SHA256"), digest)
                }
        }
    }

    @Test
    fun saysWhatIsWrong() {
        val key = KanadePrivateNet.newDeviceKey()
        for ((builder, error) in listOf(
            KanadeClient.Builder() to KanadeError.CONFIG,
            KanadeClient.Builder().link("kanade://nobody") to KanadeError.CONFIG,
            builder() to KanadeError.CONFIG,
            builder(password = "a\u0000b").proxy(inbounds()) to KanadeError.ARGUMENT,
            builder().proxy(inbounds()).limits(KanadeLimits(memory = 1000)) to KanadeError.ARGUMENT,
            builder().privateNet(KanadePrivateNet("no key")) to KanadeError.ARGUMENT,
            builder().privateNet(KanadePrivateNet(key).gateway(KanadeGateway("My home"))) to KanadeError.CONFIG,
            builder(password = "wrong \uD83C\uDFB9").proxy(inbounds()) to KanadeError.REFUSED,
        )) {
            try {
                builder.start(20_000).close()
                fail("no $error")
            } catch (e: KanadeException) {
                assertEquals(error, e.error)
            }
        }
    }

    @Test
    fun releasesWhatIsOpen() {
        val limits = KanadeLimits(connections = 100, idleTimeoutMillis = 300_000, memory = 4L shl 30)
        builder().proxy(inbounds()).limits(limits).start(20_000).use { client ->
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
        val client = builder().proxy(inbounds()).start(20_000)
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
