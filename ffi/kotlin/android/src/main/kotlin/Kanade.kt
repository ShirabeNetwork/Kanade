/**
 * A kanade client inside of an Android app.
 *
 * Experimental: this may still change in incompatible ways before 1.0.
 */
package io.github.shirabenetwork.kanade

import java.io.File
import java.util.concurrent.locks.ReentrantReadWriteLock
import kotlin.concurrent.read
import kotlin.concurrent.write

/** What makes uploads survive packet loss. */
public enum class KanadeLoss { B2ON, B2ON_RECOVERY }

/**
 * A server and a login.
 *
 * @property name its domain name, which is also the name in its certificate
 * @property ip connect to this address instead of resolving the name
 * @property sni the name in the certificate, for a server that is reached at another one, such as
 *   a relay
 * @property ca a PEM file with the only root certificates to trust
 */
public class KanadeServer(
    public val name: String,
    public val username: String,
    public val password: String,
    public val port: Int = 443,
    public val ip: String? = null,
    public val sni: String? = null,
    public val ca: File? = null,
) {
    /** Without the password. */
    override fun toString(): String = "$username@$name:$port"
}

/**
 * A SOCKS5 proxy for TCP and UDP. With a user name and a password, applications have to log in.
 *
 * @property port 0 lets the system choose, see [KanadeClient.socks5Port]
 * @property address the IP address to listen on. Everybody who can reach it can use the server,
 *   also the other apps of the phone or users of the computer.
 */
public class KanadeSocks5(
    public val port: Int = 0,
    public val address: String = "127.0.0.1",
    public val username: String? = null,
    public val password: String? = null,
)

/**
 * A port that leads to one target.
 *
 * @property target a name or an address with a port as the server sees it, such as "example.net:22"
 */
public class KanadeForward(
    public val target: String,
    public val port: Int = 0,
    public val address: String = "127.0.0.1",
)

/**
 * For a phone with little memory. A client that comes to a limit closes connections and UDP flows,
 * those that have been quiet the longest first, and applications see that they have been cut. 0 leaves
 * what the file says, or else no limit.
 *
 * @property connections the most TCP connections and UDP flows at once. One more takes the place of a
 *   quiet one, or is refused if there is none.
 * @property idleTimeoutMillis closes those without a byte in either direction for this long
 * @property memory what the process may use, in bytes, at least 16 MiB. This is about everything in
 *   it, but only connections can be closed.
 */
public class KanadeLimits @JvmOverloads constructor(
    public val connections: Int = 0,
    public val idleTimeoutMillis: Long = 0,
    public val memory: Long = 0,
)

/**
 * What a client needs: a server, from any of [file], [link] and [server], and something to listen on.
 *
 * @property file a configuration file of kanade-client. This is the only way to private networks for
 *   now. The other settings change it further.
 * @property link a kanade:// link with a server
 * @property loss what the file or the link says if it is null
 * @property libcronet the libcronet shared library, by default the one that comes with this. It
 *   becomes a part of the process, so never take the path from somebody you do not trust.
 * @property limits when to close connections
 */
public class KanadeConfig @JvmOverloads constructor(
    public val server: KanadeServer? = null,
    public val socks5: List<KanadeSocks5> = emptyList(),
    public val forward: List<KanadeForward> = emptyList(),
    public val forwardUdp: List<KanadeForward> = emptyList(),
    public val file: File? = null,
    public val link: String? = null,
    public val loss: KanadeLoss? = null,
    public val libcronet: File? = null,
    public val limits: KanadeLimits = KanadeLimits(),
)

/** What went wrong. */
public enum class KanadeError(internal val status: Int) {
    /** A setting is not what it should be. */
    ARGUMENT(1),

    /** A setting is missing or wrong. */
    CONFIG(2),

    /** It cannot listen, most likely because the port is taken. */
    LISTEN(3),

    /** libcronet is not there or does not start. */
    LIBCRONET(4),

    /** The server does not answer or has another certificate. */
    UNREACHABLE(5),

    /** The server does not accept the login or is not a kanade server. Servers do not tell which. */
    REFUSED(6),

    /** A mistake in the library. */
    INTERNAL(7),
}

/** The message is for people, never contains the password, and may change. */
public class KanadeException internal constructor(status: Int, message: String?) :
    Exception(message ?: "a setting is not what it should be") {
    public val error: KanadeError = KanadeError.entries.find { it.status == status } ?: KanadeError.INTERNAL
}

/**
 * What a client does and holds at the moment.
 *
 * @property connections open TCP connections of applications
 * @property flows open UDP flows
 * @property buffered the memory in the buffers of both. What Chromium has received and an application
 *   has not taken yet is not in here.
 * @property sent bytes that applications have sent since the start
 * @property received bytes that they have got
 * @property closed connections and flows that a limit or [KanadeClient.release] has closed
 * @property refused those that a limit has kept from opening
 * @property memory what the whole process uses, as the system counts it. 0 if it is not known.
 * @property memoryLimit how much that may become. 0 if there is no limit.
 */
public class KanadeStats internal constructor(values: LongArray) {
    public val connections: Long = values[0]
    public val flows: Long = values[1]
    public val buffered: Long = values[2]
    public val sent: Long = values[3]
    public val received: Long = values[4]
    public val closed: Long = values[5]
    public val refused: Long = values[6]
    public val memory: Long = values[7]
    public val memoryLimit: Long = values[8]

    override fun toString(): String =
        "connections=$connections flows=$flows buffered=$buffered sent=$sent received=$received " +
            "closed=$closed refused=$refused memory=$memory memoryLimit=$memoryLimit"
}

public enum class KanadeLogLevel {
    ERROR,
    WARN,
    INFO,

    /** Names the targets that applications connect to. */
    DEBUG,
}

public fun interface KanadeLog {
    /** Called on several threads at once. It must return soon and must not call [KanadeClient]. */
    public fun log(level: KanadeLogLevel, message: String)
}

/**
 * A running client. All methods block, so do not call them on the main thread, and may be called on
 * any other. It has to be closed, or it runs until the process ends.
 */
public class KanadeClient private constructor(private var client: Long) : AutoCloseable {
    /** Written to end it, read for everything else. */
    private val lock = ReentrantReadWriteLock()

    /**
     * See whether the server answers and accepts the login now.
     *
     * @throws KanadeException if not
     * @throws IllegalStateException if this is closed
     */
    @Throws(KanadeException::class)
    public fun check(timeoutMillis: Long): Unit = lock.read {
        check(client != 0L) { "the client is closed" }
        Native.check(client, milliseconds(timeoutMillis))
    }

    /** The port of the SOCKS5 proxy with this index in the configuration, 0 if there is none. */
    @JvmOverloads
    public fun socks5Port(index: Int = 0): Int = port(0, index)

    /** The port of the TCP forward with this index in the configuration, 0 if there is none. */
    @JvmOverloads
    public fun forwardPort(index: Int = 0): Int = port(1, index)

    /** The port of the UDP forward with this index in the configuration, 0 if there is none. */
    @JvmOverloads
    public fun forwardUdpPort(index: Int = 0): Int = port(2, index)

    private fun port(kind: Int, index: Int): Int = lock.read {
        if (index < 0) 0 else Native.port(client, kind, index)
    }

    /**
     * What it does and holds at the moment. This is quick.
     *
     * @throws IllegalStateException if this is closed
     */
    public fun stats(): KanadeStats = lock.read {
        check(client != 0L) { "the client is closed" }
        KanadeStats(LongArray(9).also { Native.stats(client, it) })
    }

    /**
     * Close the TCP connections and UDP flows without a byte in either direction for this long, or all
     * of them with 0, and return how many there were. This is for when the system says that memory is
     * low; when it returns, theirs is free. Applications see connections that were cut and usually open
     * new ones: the ports stay open, and so does the connection to the server. Does nothing if this is
     * closed.
     */
    @JvmOverloads
    public fun release(quietMillis: Long = 0): Int = lock.read {
        Native.release(client, milliseconds(quietMillis))
    }

    /** End the client. When this returns, its ports are free and all its connections are closed. */
    override fun close(): Unit = lock.write {
        Native.stop(client)
        client = 0
    }

    public companion object {
        /** The version of the library. */
        @JvmStatic
        public val version: String
            get() = Native.version()

        /**
         * Start a client and see that the server answers and accepts the login.
         *
         * @param timeoutMillis how long that may take. With 0 it does not ask the server; the client
         *   then connects when an application first needs it. A client connects again by itself
         *   whenever the network comes back.
         * @throws KanadeException if it cannot; nothing is left running
         */
        @JvmStatic
        @Throws(KanadeException::class)
        public fun start(config: KanadeConfig, timeoutMillis: Long): KanadeClient {
            val server = config.server
            val inbounds = config.socks5.map { Triple(0, it.address, it.port) to listOf(it.username, it.password) } +
                config.forward.map { Triple(1, it.address, it.port) to listOf(it.target, null) } +
                config.forwardUdp.map { Triple(2, it.address, it.port) to listOf(it.target, null) }
            val client = Native.start(
                arrayOf(
                    config.file?.path, config.link, config.libcronet?.path,
                    server?.name, server?.username, server?.password, server?.ip, server?.sni, server?.ca?.path,
                ),
                port(server?.port ?: 443),
                config.loss?.ordinal ?: -1,
                config.limits.run {
                    longArrayOf(connections.toLong(), milliseconds(idleTimeoutMillis).toLong(), memory)
                }.onEach { require(it >= 0) { "a limit is negative" } },
                inbounds.map { it.first.first }.toIntArray(),
                inbounds.map { port(it.first.third) }.toIntArray(),
                inbounds.flatMap { listOf(it.first.second) + it.second }.toTypedArray(),
                milliseconds(timeoutMillis),
            )
            return KanadeClient(client)
        }

        /** Hand every message up to [level] to [log], for all clients. null, the default, logs nothing. */
        @JvmStatic
        public fun setLog(level: KanadeLogLevel, log: KanadeLog?): Unit = Native.setLog(level.ordinal + 1, log)

        private fun milliseconds(timeout: Long) = timeout.coerceIn(0, Int.MAX_VALUE.toLong()).toInt()

        private fun port(port: Int) = port.also {
            require(it in 0..0xffff) { "$it is not a port" }
        }
    }
}

/** kanade_jni.c, which throws [KanadeException]. */
internal object Native {
    init {
        loadLibraries()
        val version = apiVersion()
        check(version == 1) { "libkanade has version $version of the interface instead of 1" }
    }

    @JvmStatic external fun apiVersion(): Int

    @JvmStatic external fun version(): String

    @JvmStatic external fun start(
        texts: Array<String?>, port: Int, loss: Int, limits: LongArray,
        kinds: IntArray, ports: IntArray, inbounds: Array<String?>, timeout: Int,
    ): Long

    @JvmStatic external fun check(client: Long, timeout: Int)

    @JvmStatic external fun port(client: Long, kind: Int, index: Int): Int

    @JvmStatic external fun stats(client: Long, values: LongArray)

    @JvmStatic external fun release(client: Long, quiet: Int): Int

    @JvmStatic external fun stop(client: Long)

    @JvmStatic external fun setLog(level: Int, log: KanadeLog?)

    /** Called by kanade_jni.c. */
    @JvmStatic
    fun log(log: KanadeLog, level: Int, message: ByteArray) {
        try {
            log.log(KanadeLogLevel.entries[level.coerceIn(1, 4) - 1], message.decodeToString())
        } catch (_: Exception) {
            // It must not go through the library.
        }
    }
}
