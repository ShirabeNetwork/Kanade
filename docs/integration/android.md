# kanade on Android, in Kotlin and Java

[All integrations](README.md) · **Experimental**

For Android 7.0 (API 24) or later on arm64, arm and x64. Tested in emulators with Android 11 and 15, not yet on a real phone.

## Install

The package is in the Maven registry of GitHub Packages. GitHub lets nobody download from there without an account, though the package is public. If you do not want that, [take it from the release](#without-an-account-at-github).

Make a [personal access token (classic)](https://github.com/settings/tokens) with the scope `read:packages` and nothing else, and put it into `~/.gradle/gradle.properties`. That is outside of your project, so it does not get into the repository:

```properties
kanadeUsername=your name at GitHub
kanadePassword=the token
```

```kotlin
// settings.gradle.kts
dependencyResolutionManagement {
    repositories {
        google()
        mavenCentral()
        maven {
            // Gradle reads kanadeUsername and kanadePassword because of this name.
            name = "kanade"
            url = uri("https://maven.pkg.github.com/ShirabeNetwork/Kanade")
            credentials(PasswordCredentials::class)
            content { includeGroup("io.github.shirabenetwork") }
        }
    }
}
```

```kotlin
// build.gradle.kts of the app
dependencies {
    implementation("io.github.shirabenetwork:kanade-android:0.4.2-beta")
}
```

The package has everything in it: the native libraries, the permission to use the network, and the rules for R8. An App Bundle gives each phone only the libraries for its processor.

### Without an account at GitHub

Download `kanade-maven-0.4.2-beta.zip` from the [release](https://github.com/ShirabeNetwork/Kanade/releases/tag/v0.4.2-beta) and unpack it into a directory of your project, here `kanade-maven`. It is a Maven repository with the same files. In `settings.gradle.kts`, use it in place of the other:

```kotlin
maven {
    url = uri("kanade-maven")
    content { includeGroup("io.github.shirabenetwork") }
}
```

## Use it

One client for the whole app, and an OkHttp that uses it:

```kotlin
import io.github.shirabenetwork.kanade.KanadeClient
import io.github.shirabenetwork.kanade.KanadeInbounds
import io.github.shirabenetwork.kanade.KanadeServer
import java.net.Authenticator
import java.net.InetSocketAddress
import java.net.PasswordAuthentication
import java.net.Proxy
import java.util.UUID
import okhttp3.OkHttpClient

/** Both functions block, so not on the main thread. */
object Tunnel {
    // Without a login, every app on the phone could use the server.
    private val login = UUID.randomUUID().toString()
    private var client: KanadeClient? = null

    /** Throws a KanadeException if it does not start within 10 seconds. */
    @Synchronized
    fun start(password: String): OkHttpClient {
        stop()
        val port = KanadeClient.Builder()
            .server(KanadeServer("proxy.example.org", username = "alice", password = password))
            .proxy(KanadeInbounds().socks5(username = "app", password = login))
            .start(timeoutMillis = 10_000)
            .also { client = it }
            .socks5Port()

        // Java has no other way to log in to a SOCKS5 proxy. It is one for the whole app.
        Authenticator.setDefault(object : Authenticator() {
            override fun getPasswordAuthentication(): PasswordAuthentication? =
                if (requestingProtocol == "SOCKS5" && requestingPort == port) {
                    PasswordAuthentication("app", login.toCharArray())
                } else {
                    null
                }
        })
        return OkHttpClient.Builder()
            .proxy(Proxy(Proxy.Type.SOCKS, InetSocketAddress("127.0.0.1", port)))
            .build()
    }

    @Synchronized
    fun stop() {
        client?.close()
        client = null
    }
}
```

And a page through it:

```kotlin
import io.github.shirabenetwork.kanade.KanadeError
import io.github.shirabenetwork.kanade.KanadeException
import java.io.IOException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import okhttp3.Request

fun advice(error: KanadeError): String = when (error) {
    KanadeError.ARGUMENT, KanadeError.CONFIG -> "check the settings"
    KanadeError.LISTEN -> "the port is taken"
    KanadeError.LIBCRONET -> "install this app again"
    KanadeError.UNREACHABLE -> "check the network and try again"
    KanadeError.REFUSED -> "check the user name and the password"
    else -> "please report this" // INTERNAL, and what later versions add
}

suspend fun load(password: String): String = withContext(Dispatchers.IO) {
    try {
        val request = Request.Builder().url("https://example.com/").build()
        Tunnel.start(password).newCall(request).execute().use { it.body?.string().orEmpty() }
    } catch (e: KanadeException) {
        "${e.message}: ${advice(e.error)}"
    } catch (e: IOException) {
        "The page did not load: ${e.message}"
    }
}
```

OkHttp leaves names to a SOCKS proxy, so nothing is looked up outside of the tunnel. `HttpURLConnection` works too, with `url.openConnection(proxy)`.

In Java, all arguments up to the last one that you need have to be there:

```java
KanadeClient.Builder builder = new KanadeClient.Builder()
        .server(new KanadeServer("proxy.example.org", "alice", password))
        .proxy(new KanadeInbounds().socks5(0, "127.0.0.1", "app", login));
try (KanadeClient client = builder.start(10_000)) {
    int port = client.socks5Port();
    // ...
} catch (KanadeException e) {
    Log.w("app", e.getError() + ": " + e.getMessage());
}
```

### More settings

All of them are steps of the builder:

- `link("kanade://…")` takes the server from a link instead.
- `KanadeInbounds().forward("irc.example.net:6667")` opens a port that leads to one target, for libraries that know no SOCKS5, and `forwardUdp` does the same for UDP. `client.forwardPort()` is the first of them.
- `limits` says when to close connections, [see below](#memory-and-connections).
- `file` reads a configuration file of `kanade-client`. The other steps change it further.

### Private networks

[What they are, and what the server needs](README.md#private-networks). Each device makes a key at its first start:

```kotlin
val key = KanadePrivateNet.newDeviceKey()       // a secret, to keep like a password
val publicKey = KanadePrivateNet.publicKey(key) // for the other side
```

The visitor reaches the network through ports that lead into it:

```kotlin
val visitor = KanadeClient.Builder()
    .server(server)
    .privateNet(
        KanadePrivateNet(key).network("home", gatewayPublicKey, KanadeInbounds().forward("192.168.1.1:80")),
    )
    .start(timeoutMillis = 10_000)
val port = visitor.forwardPort(network = "home") // the web page of the router
```

`http://127.0.0.1:$port/` is then that page, for OkHttp without a proxy or for a `WebView`. Android wants a setting for `http://`, [see below](#when-it-does-not-work).

The gateway needs no ports, only the devices that may come in, and what each of them may reach:

```kotlin
val gateway = KanadeClient.Builder()
    .server(server)
    .privateNet(
        KanadePrivateNet(key).gateway(
            KanadeGateway("home").visitor("laptop", laptopPublicKey, "tcp://192.168.1.1:80", "udp://192.168.1.1:53"),
        ),
    )
    .start(timeoutMillis = 10_000)
```

It has to run all the time, so on a phone it needs [a foreground service](#in-the-background), and a computer is the better choice.

## Errors

`start` and `check` throw a `KanadeException` with an `error`:

| Error | Meaning | What to do |
|---|---|---|
| `ARGUMENT` | A setting is not what it should be, such as a name instead of an IP address. | If the user typed it, ask again. |
| `CONFIG` | A setting is missing or wrong. | The same. |
| `LISTEN` | The port is most likely taken, for example by another app. | Use port 0 and `socks5Port()`. |
| `LIBCRONET` | libcronet is not there or does not start. | The APK is incomplete. |
| `UNREACHABLE` | The server does not answer, or has another certificate. | Try again later. |
| `REFUSED` | The server does not accept the login, or is no kanade server. | Ask for the login. Do not try again with the same one. |
| `INTERNAL` | A mistake in the library. | Report it. |

After `start` has thrown, nothing is left running. A client that has been closed throws an `IllegalStateException` from `check`. If the client runs but a page does not load, OkHttp throws its usual `IOException`.

An app that may start without a network passes 0 as the time. Then `start` does not ask the server, and the client connects when it is first needed. `check` asks at any time.

For more detail, take the log. The function is called on several threads at once and must not call `KanadeClient`:

```kotlin
KanadeClient.setLog(KanadeLogLevel.INFO) { level, message -> Log.i("kanade", "$level $message") }
```

## While it runs

- A client connects again by itself after the network was gone or changed, for example from Wi-Fi to mobile data.
- `close` closes all connections and returns when that is done. All methods may be called on any thread but the main one.
- The client lives as long as the process of your app, and Android ends that when it needs the memory.

### Memory and connections

[What takes memory, and what the limits do](README.md#memory-and-connections). Android has no limit for the memory of native code. It ends processes when the phone runs out of memory, and those that take much go first. So say what your app can do without:

```kotlin
builder.limits(KanadeLimits(connections = 200, idleTimeoutMillis = 10 * 60_000))
```

`memory` is a limit for the whole process, with the heap of Java and everything else, so it only fits if you know what the rest of your app takes.

`client.stats()` says how many connections and UDP flows are open and how much memory the process uses. Close them yourself when Android asks for memory. This belongs into your `Application`, with `fun release(quietMillis: Long) = client?.release(quietMillis)` in `Tunnel`:

```kotlin
override fun onTrimMemory(level: Int) {
    super.onTrimMemory(level)
    when {
        // Nothing of the app is visible any more, and Android may end it at any time.
        level >= ComponentCallbacks2.TRIM_MEMORY_BACKGROUND -> thread { Tunnel.release(quietMillis = 0) }
        level >= ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN -> thread { Tunnel.release(quietMillis = 60_000) }
    }
}
```

It needs the thread because `release` waits until the memory is free, usually some milliseconds and at most about a second. What Android does not say from version 14 on is that memory gets low while your app is visible or has a foreground service. That is what the limits are for.

### In the background

An app that needs the client in the background needs a foreground service, which keeps the process:

```kotlin
import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.IBinder
import androidx.core.app.NotificationChannelCompat
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.ServiceCompat

class TunnelService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val channel = NotificationChannelCompat.Builder("tunnel", NotificationManagerCompat.IMPORTANCE_LOW)
            .setName("Connection")
            .build()
        NotificationManagerCompat.from(this).createNotificationChannel(channel)
        val notification = NotificationCompat.Builder(this, channel.id)
            .setSmallIcon(android.R.drawable.stat_sys_upload_done)
            .setContentTitle("Connected")
            .setOngoing(true)
            .build()
        ServiceCompat.startForeground(this, 1, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
        // If Android ends the process, the client is gone too.
        return START_NOT_STICKY
    }
}
```

```xml
<uses-permission android:name="android.permission.FOREGROUND_SERVICE" />
<uses-permission android:name="android.permission.FOREGROUND_SERVICE_SPECIAL_USE" />
<uses-permission android:name="android.permission.POST_NOTIFICATIONS" />

<application>
    <service
        android:name=".TunnelService"
        android:exported="false"
        android:foregroundServiceType="specialUse">
        <property
            android:name="android.app.PROPERTY_SPECIAL_USE_FGS_SUBTYPE"
            android:value="Keeps the connection to the server of the user" />
    </service>
</application>
```

Start it with `ContextCompat.startForegroundService` while your app is visible, and end it with `stopService`. Google Play looks at every app with this type of service. Nobody has measured yet how well a connection holds while a phone sleeps for hours.

### In a VPN app

The library has no VPN in it, and cannot call `VpnService.protect` for its connection to the server. So keep your own app out of your VPN, or that connection goes in circles:

```kotlin
builder.addDisallowedApplication(packageName)
```

## Ship it

The native libraries need no setting for phones with pages of 16 kB. The licences that your app has to pass on are in its assets, below `kanade/`; show them where your app shows licences.

## When it does not work

| What you see | Why |
|---|---|
| `Gradle properties are missing for 'kanade' credentials` | `kanadeUsername` and `kanadePassword` are not in `~/.gradle/gradle.properties`. |
| `Received status code 401` or `403`, for `maven.pkg.github.com` | The token has expired, does not have `read:packages`, or is a fine-grained one. GitHub Packages only takes the classic ones. |
| `Could not find io.github.shirabenetwork:kanade-android` | With the package from the release: `uri("kanade-maven")` is not the directory that has `io/` in it. |
| `UnsatisfiedLinkError` | The phone or emulator is one with x86 without 64 bit, or `abiFilters` leave its processor out. |
| `NetworkOnMainThreadException`, or the app does not respond | Something is called on the main thread. |
| `SOCKS : authentication failed` | The `Authenticator` is not set, or something else in the app has replaced it. |
| `CLEARTEXT communication not permitted` | The website is `http://`. Android wants a setting for that, with or without kanade. |
| `UNREACHABLE` though the server runs | It needs UDP, by default to port 443. Some networks block that. |
