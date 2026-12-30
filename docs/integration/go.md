# kanade in Go

[All integrations](README.md) · **Experimental**

For Go 1.22 or later with cgo, on Linux with glibc 2.34 or later (x64, arm64), macOS 13 or later, and Windows 10 or later (x64). cgo needs a C compiler, on Windows for example that of MinGW-w64.

## Install

The module, in the directory of yours:

```sh
go get github.com/ShirabeNetwork/Kanade/ffi/go@v0.4.2-beta
```

And the library that it calls:

```sh
version=0.4.2-beta
target=linux-x64   # or linux-arm64, macos-arm64, macos-x64
url=https://github.com/ShirabeNetwork/Kanade/releases/download/v$version
curl -L -O $url/libkanade-$version-$target.tar.gz -O $url/SHA256SUMS
shasum -a 256 --check --ignore-missing SHA256SUMS
tar xzf libkanade-$version-$target.tar.gz
```

For Windows it is `libkanade-0.4.2-beta-windows-x64.zip`. Say where it is when you build:

```sh
lib=$PWD/libkanade-0.4.2-beta-linux-x64/lib
CGO_LDFLAGS="-L$lib -Wl,-rpath,$lib" go build
```

## Use it

This starts a client, loads a page through it, and stops it.

```go
package main

import (
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"time"

	kanade "github.com/ShirabeNetwork/Kanade/ffi/go"
)

func advice(err error) string {
	var e *kanade.Error
	if !errors.As(err, &e) {
		return "not an error of kanade"
	}
	switch e.Status {
	case kanade.InvalidArgument, kanade.InvalidConfig:
		return "check the settings"
	case kanade.CannotListen:
		return "the port is taken"
	case kanade.NoLibcronet:
		return "install this program again"
	case kanade.Unreachable:
		return "check the network and try again"
	case kanade.Refused:
		return "check the user name and the password"
	default: // kanade.Internal, and what later versions add
		return "please report this"
	}
}

func run() error {
	// Without a login, every program on this computer could use the server.
	secret := make([]byte, 16)
	if _, err := rand.Read(secret); err != nil {
		return err
	}
	login := hex.EncodeToString(secret)

	client, err := kanade.NewBuilder().
		Server(kanade.Server{
			Name:     "proxy.example.org",
			Username: "alice",
			Password: os.Getenv("KANADE_PASSWORD"),
		}).
		Proxy(kanade.NewInbounds().Socks5(kanade.Socks5{Username: "app", Password: login})).
		Start(10 * time.Second)
	if err != nil {
		return err
	}
	defer client.Stop()

	web := &http.Client{Transport: &http.Transport{Proxy: http.ProxyURL(&url.URL{
		Scheme: "socks5",
		User:   url.UserPassword("app", login),
		Host:   fmt.Sprintf("127.0.0.1:%d", client.Port(kanade.InboundSocks5, 0)),
	})}}
	response, err := web.Get("https://example.com/")
	if err != nil {
		return err
	}
	defer response.Body.Close()
	_, err = io.Copy(os.Stdout, response.Body)
	return err
}

func main() {
	if err := run(); err != nil {
		fmt.Fprintf(os.Stderr, "%v: %s\n", err, advice(err))
		os.Exit(1)
	}
}
```

`net/http` leaves names to a SOCKS5 proxy, so nothing is looked up outside of the tunnel. Other code should use a dialer that does the same.

### More settings

All of them are steps of the builder:

- `Link("kanade://…")` takes the server from a link instead.
- `NewInbounds().Forward(kanade.Forward{Target: "irc.example.net:6667"})` opens a port that leads to one target, for programs that know no SOCKS5, and `ForwardUDP` does the same for UDP. `client.Port(kanade.InboundForward, 0)` is the first of them.
- `Port` is 0 in the example, so the system chooses one that is free.
- `Limits` is for devices with little memory, [see below](#memory-and-connections).
- `File` reads a configuration file of `kanade-client`. The other steps change it further.

### Private networks

[What they are, and what the server needs](README.md#private-networks). Each device makes a key at its first start:

```go
key, err := kanade.NewDeviceKey()       // a secret, to keep like a password
publicKey, err := kanade.PublicKey(key) // for the other side
```

The visitor reaches the network through ports that lead into it:

```go
client, err := kanade.NewBuilder().
	Server(server).
	PrivateNet(kanade.NewPrivateNet(key).
		Network("home", gatewayPublicKey, kanade.NewInbounds().
			Forward(kanade.Forward{Target: "192.168.1.1:80"}))).
	Start(10 * time.Second)
```

`client.NetworkPort("home", kanade.InboundForward, 0)` is then the port of the router's web page. The gateway needs no ports, only the devices that may come in, and what each of them may reach:

```go
client, err := kanade.NewBuilder().
	Server(server).
	PrivateNet(kanade.NewPrivateNet(key).
		Gateway(kanade.NewGateway("home").
			Visitor("laptop", laptopPublicKey, "tcp://192.168.1.1:80", "udp://192.168.1.1:53"))).
	Start(10 * time.Second)
```

## Errors

What `Start` and `Check` return is a `*kanade.Error` with a `Status`:

| Status | Meaning | What to do |
|---|---|---|
| `InvalidArgument` | A setting is not what it should be, such as a name instead of an IP address. | If the user typed it, ask again. |
| `InvalidConfig` | A setting is missing or wrong. | The same. |
| `CannotListen` | The port is most likely taken. | Use port 0 and `client.Port`. |
| `NoLibcronet` | libcronet is not there or does not start. | It has to be in the same directory as libkanade. |
| `Unreachable` | The server does not answer, or has another certificate. | Try again later. |
| `Refused` | The server does not accept the login, or is no kanade server. | Ask for the login. Do not try again with the same one. |
| `Internal` | A mistake in the library. | Report it. |

After `Start` has failed, nothing is left running. A client that has been stopped returns `kanade.ErrStopped`, which is no `*kanade.Error`.

A program that may start without a network passes 0 as the time. Then `Start` does not ask the server, and the client connects when it is first needed. `client.Check` asks at any time.

For more detail, take the log. The function is called from several goroutines at once and must not call the package:

```go
kanade.SetLog(kanade.LogInfo, func(level kanade.LogLevel, message string) {
	slog.Info(message, "kanade", level)
})
```

## While it runs

- A client connects again by itself after the network was gone.
- `Stop` closes all connections and returns when that is done. All methods may be called at any time and from any goroutine, also after `Stop`.
- A client that nobody stops runs until the program ends.

### Memory and connections

[What takes memory, and what the limits do](README.md#memory-and-connections). In Go they are a step of the builder:

```go
builder.Limits(kanade.Limits{Connections: 200, IdleTimeout: 10 * time.Minute, Memory: 64 << 20})
```

`client.Stats()` says how many connections and UDP flows are open and how much memory the process uses. `client.Release(time.Minute)` closes what has been quiet for a minute, and `client.Release(0)` everything. The client itself goes on. The memory of the process includes that of Go's own heap, so leave room for it.

## Ship it

Your program needs libkanade and libcronet, both in the same directory.

- **Linux:** put them next to your program and build with `CGO_LDFLAGS="-L$lib -Wl,-rpath,\$ORIGIN"`.
- **macOS:** the same with `-Wl,-rpath,@executable_path`. Sign both libraries with your own identity, they have only an ad hoc signature.
- **Windows:** both DLLs go next to the `.exe`.

Pass on what is in `licenses/` of the archive.

## When it does not work

| What you see | Why |
|---|---|
| `build constraints exclude all Go files` | cgo is off, for example because you build for another system. Set `CGO_ENABLED=1` and a compiler for that system. |
| `cannot find -lkanade`, `library 'kanade' not found` | `CGO_LDFLAGS` does not name the directory of the library. |
| `error while loading shared libraries: libkanade.so` | The program does not find it at run time. That is what the rpath is for. |
| `libkanade has version … of the interface` | The module and the archive are not from the same release. |
| `Unreachable` though the server runs | It needs UDP, by default to port 443. Many company networks block that. |
