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
public class KanadeServer @JvmOverloads constructor(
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
 * Ports of this phone for its applications. What they lead to depends on where these are given: to
 * [KanadeClient.Builder.proxy] or to [KanadePrivateNet.network].
 *
 * Port 0 lets the system choose, see [KanadeClient.socks5Port]. Everybody who can reach the address can
 * use the port, also the other apps of the phone or users of the computer.
 */
public class KanadeInbounds {
    internal class Inbound(val kind: Int, val address: String, val port: Int, val first: String?, val second: String?)

    internal val all = mutableListOf<Inbound>()

    /** A SOCKS5 proxy for TCP and UDP. With a user name and a password, applications have to log in. */
    @JvmOverloads
    public fun socks5(
        port: Int = 0,
        address: String = "127.0.0.1",
        username: String? = null,
        password: String? = null,
    ): KanadeInbounds = apply { all += Inbound(0, address, port, username, password) }

    /**
     * A TCP port that leads to one target.
     *
     * @param target a name or an address with a port as the server sees it, such as "example.net:22",
     *   or an IPv4 address in a private network
     */
    @JvmOverloads
    public fun forward(target: String, port: Int = 0, address: String = "127.0.0.1"): KanadeInbounds =
        apply { all += Inbound(1, address, port, target, null) }

    /** The same for UDP. */
    @JvmOverloads
    public fun forwardUdp(target: String, port: Int = 0, address: String = "127.0.0.1"): KanadeInbounds =
        apply { all += Inbound(2, address, port, target, null) }
}

/**
 * Who may come into the network that this phone is in. Nobody at first.
 *
 * @property id what the server and visitors call it: up to 63 lowercase letters, digits and hyphens
 */
public class KanadeGateway(public val id: String) {
    internal val visitors = mutableListOf<String>()

    /**
     * Let a device reach what the rules allow, and nothing else.
     *
     * @param name for the log
     * @param key its public key
     * @param allow rules: a protocol, an IPv4 address or network, and a port or *, such as
     *   "tcp://192.168.1.1:80" or "udp://192.168.1.16/28:*"
     */
    public fun visitor(name: String, key: String, vararg allow: String): KanadeGateway =
        apply { visitors += listOf(name, key, allow.joinToString(" ")) }
}

/**
 * What a client has to do with private networks: visit them, or let others into the one that this phone
 * is in. No port to the outside is open for that; both sides only connect to the server, which has to
 * allow it.
 *
 * @param deviceKey from [newDeviceKey]. It is how others recognize this device.
 */
public class KanadePrivateNet(internal val deviceKey: String) {
    internal class Network(val id: String, val key: String, val inbounds: KanadeInbounds)

    internal val networks = mutableListOf<Network>()
    internal var gateway: KanadeGateway? = null

    /**
     * Visit a network. Everything that arrives at the inbounds goes into it, and nothing to the internet.
     *
     * @param id the ID of its gateway
     * @param key the public key of its gateway
     */
    public fun network(id: String, key: String, inbounds: KanadeInbounds): KanadePrivateNet =
        apply { networks += Network(id, key, inbounds) }

    /** Let others into the network that this phone is in. */
    public fun gateway(gateway: KanadeGateway): KanadePrivateNet = apply { this.gateway = gateway }

    public companion object {
        /**
         * Make a key. It is a secret: make it once for each device and keep it where the system keeps
         * passwords.
         */
        @JvmStatic
        public fun newDeviceKey(): String = checkNotNull(Native.newDeviceKey()) { "cannot make a key" }

        /**
         * The half of a device key that others need to know this device.
         *
         * @throws IllegalArgumentException if this is not a device key
         */
        @JvmStatic
        public fun publicKey(deviceKey: String): String =
            requireNotNull(Native.publicKey(deviceKey)) { "this is not a device key" }
    }
}

/**
 * For a phone with little memory. A client that comes to a limit closes connections and UDP flows,
 * those that have been quiet the longest first, and applications see that they have been cut. 0 leaves
 * what a file says, or else no limit.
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
 * A running client, from [Builder]. All methods block, so do not call them on the main thread, and may be called on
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

    /**
     * The port of a SOCKS5 inbound, 0 if there is none.
     *
     * @param index its index, in the order in which they were added
     * @param network the ID of the private network that it leads into, or null for those of
     *   [Builder.proxy]
     */
    @JvmOverloads
    public fun socks5Port(index: Int = 0, network: String? = null): Int = port(0, index, network)

    /** The port of a TCP forward, as for [socks5Port]. */
    @JvmOverloads
    public fun forwardPort(index: Int = 0, network: String? = null): Int = port(1, index, network)

    /** The port of a UDP forward, as for [socks5Port]. */
    @JvmOverloads
    public fun forwardUdpPort(index: Int = 0, network: String? = null): Int = port(2, index, network)

    private fun port(kind: Int, index: Int, network: String?): Int = lock.read {
        if (index < 0) 0 else Native.port(client, network, kind, index)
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

    /**
     * Puts a client together. Every step is optional, but there must be a server, from [server] or
     * [link], and something to do: a proxy or a private network. What is wrong with the settings, [start]
     * says.
     */
    public class Builder {
        private var server: KanadeServer? = null
        private var link: String? = null
        private var file: File? = null
        private var libcronet: File? = null
        private var proxy: KanadeInbounds? = null
        private var privateNet: KanadePrivateNet? = null
        private var loss: KanadeLoss? = null
        private var limits = KanadeLimits()

        public fun server(server: KanadeServer): Builder = apply { this.server = server }

        /** Take the server from a kanade:// link. */
        public fun link(link: String): Builder = apply { this.link = link }

        /** Lead applications through the server to the internet. */
        public fun proxy(inbounds: KanadeInbounds): Builder = apply { proxy = inbounds }

        /** Visit private networks, or let others into this one. */
        public fun privateNet(net: KanadePrivateNet): Builder = apply { privateNet = net }

        /** [KanadeLoss.B2ON] by default. */
        public fun loss(loss: KanadeLoss): Builder = apply { this.loss = loss }

        /** When to close connections. */
        public fun limits(limits: KanadeLimits): Builder = apply { this.limits = limits }

        /**
         * The libcronet shared library, by default the one that comes with this. It becomes a part of the
         * process, so never take the path from somebody you do not trust.
         */
        public fun libcronet(library: File): Builder = apply { libcronet = library }

        /** Read a configuration file of the program kanade-client first. All other steps change it further. */
        public fun file(file: File): Builder = apply { this.file = file }

        /**
         * Start a client and see that the server answers and accepts the login.
         *
         * @param timeoutMillis how long that may take. With 0 it does not ask the server; the client
         *   then connects when an application first needs it. A client connects again by itself
         *   whenever the network comes back.
         * @throws KanadeException if it cannot; nothing is left running
         */
        @Throws(KanadeException::class)
        public fun start(timeoutMillis: Long): KanadeClient {
            val networks = privateNet?.networks.orEmpty()
            // Each with the ID of its network.
            val inbounds: List<Pair<String?, KanadeInbounds.Inbound>> = proxy?.all.orEmpty().map { null to it } +
                networks.flatMap { network -> network.inbounds.all.map { network.id to it } }
            val client = Native.start(
                arrayOf(
                    file?.path, link, libcronet?.path,
                    server?.name, server?.username, server?.password, server?.ip, server?.sni, server?.ca?.path,
                    privateNet?.deviceKey, privateNet?.gateway?.id,
                ),
                port(server?.port ?: 443),
                loss?.ordinal ?: -1,
                limits.run {
                    longArrayOf(connections.toLong(), milliseconds(idleTimeoutMillis).toLong(), memory)
                }.onEach { require(it >= 0) { "a limit is negative" } },
                networks.flatMap { listOf(it.id, it.key) }.toTypedArray(),
                privateNet?.gateway?.visitors.orEmpty().toTypedArray(),
                inbounds.map { (_, it) -> it.kind }.toIntArray(),
                inbounds.map { (_, it) -> port(it.port) }.toIntArray(),
                inbounds.flatMap { (network, it) -> listOf(network, it.address, it.first, it.second) }.toTypedArray(),
                milliseconds(timeoutMillis),
            )
            return KanadeClient(client)
        }
    }

    public companion object {
        /** The version of the library. */
        @JvmStatic
        public val version: String
            get() = Native.version()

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
        networks: Array<String>, visitors: Array<String>,
        kinds: IntArray, ports: IntArray, inbounds: Array<String?>, timeout: Int,
    ): Long

    @JvmStatic external fun newDeviceKey(): String?

    @JvmStatic external fun publicKey(deviceKey: String): String?

    @JvmStatic external fun check(client: Long, timeout: Int)

    @JvmStatic external fun port(client: Long, network: String?, kind: Int, index: Int): Int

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
