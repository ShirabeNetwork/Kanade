package kanade

import (
	"bytes"
	"crypto/sha256"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"os"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"
)

func server(t *testing.T) Server {
	port, err := strconv.ParseUint(os.Getenv("KANADE_PORT"), 10, 16)
	if err != nil {
		t.Skip("scripts/ffi.py runs this")
	}
	return Server{
		Name: os.Getenv("KANADE_SERVER"), Port: uint16(port),
		Username: os.Getenv("KANADE_USERNAME"), Password: os.Getenv("KANADE_PASSWORD"),
		IP: os.Getenv("KANADE_IP"), CA: os.Getenv("KANADE_CA"),
	}
}

func builder(t *testing.T) *Builder {
	return NewBuilder().Server(server(t)).Libcronet(os.Getenv("KANADE_LIBCRONET"))
}

func start(t *testing.T, builder *Builder) *Client {
	t.Helper()
	client, err := builder.Start(10 * time.Second)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(client.Stop)
	return client
}

func expect(t *testing.T, builder *Builder, status Status) {
	t.Helper()
	client, err := builder.Start(10 * time.Second)
	var failure *Error
	if client != nil || !errors.As(err, &failure) || failure.Status != status || failure.Message == "" {
		t.Fatalf("%v instead of status %d", err, status)
	}
}

func TestErrors(t *testing.T) {
	expect(t, NewBuilder(), InvalidConfig)
	expect(t, NewBuilder().File("nowhere.toml"), InvalidConfig)
	expect(t, NewBuilder().Link("kanade://nobody"), InvalidConfig)

	good := NewInbounds().Socks5(Socks5{})
	expect(t, builder(t), InvalidConfig)
	bad := server(t)
	bad.IP = "a.example"
	expect(t, builder(t).Proxy(good).Server(bad), InvalidArgument)
	expect(t, builder(t).Proxy(NewInbounds().Forward(Forward{Target: "nowhere"})), InvalidArgument)
	expect(t, builder(t).Proxy(good).Limits(Limits{Memory: 1000}), InvalidArgument)
	bad = server(t)
	bad.Password = "wrong"
	expect(t, builder(t).Proxy(good).Server(bad), Refused)
	expect(t, builder(t).Proxy(good).Libcronet("nowhere.so"), NoLibcronet)

	// They come from the library, so they need not say everything here.
	key, public := device(t)
	into := func(id, key, target string) *PrivateNet {
		own, _ := device(t)
		return NewPrivateNet(own).Network(id, key, NewInbounds().Forward(Forward{Target: target}))
	}
	expect(t, builder(t).PrivateNet(NewPrivateNet("")), InvalidArgument)
	expect(t, builder(t).PrivateNet(NewPrivateNet(public[1:]).Gateway(NewGateway("home"))), InvalidArgument)
	expect(t, builder(t).PrivateNet(into("", public, "192.168.1.1:80")), InvalidArgument)
	expect(t, builder(t).PrivateNet(into("home", "no key", "192.168.1.1:80")), InvalidConfig)
	expect(t, builder(t).PrivateNet(into("home", public, "a.example:80")), InvalidConfig)
	expect(t, builder(t).PrivateNet(NewPrivateNet(key).Gateway(NewGateway("home").Visitor("a", public, "192.168.1.1"))), InvalidConfig)
}

// device returns a new key and its public half.
func device(t *testing.T) (string, string) {
	t.Helper()
	key, err := NewDeviceKey()
	if err != nil {
		t.Fatal(err)
	}
	public, err := PublicKey(key)
	if err != nil || public == key {
		t.Fatal(public, err)
	}
	if _, err := PublicKey(key[1:]); err == nil {
		t.Fatal("half a key")
	}
	return key, public
}

func TestPrivateNet(t *testing.T) {
	website, err := url.Parse(os.Getenv("KANADE_TEST_URL"))
	if err != nil {
		t.Fatal(err)
	}
	echo := os.Getenv("KANADE_TEST_UDP")
	home, homePublic := device(t)
	laptop, laptopPublic := device(t)
	gateway := NewGateway("home").Visitor("laptop", laptopPublic, "tcp://"+website.Host, "udp://"+echo)
	start(t, builder(t).PrivateNet(NewPrivateNet(home).Gateway(gateway)))
	inside := NewInbounds().
		Forward(Forward{Target: "127.0.0.1:9"}).
		Forward(Forward{Target: website.Host}).
		ForwardUDP(Forward{Target: echo})
	visitor := start(t, builder(t).
		Proxy(NewInbounds().Forward(Forward{Target: website.Host})).
		PrivateNet(NewPrivateNet(laptop).Network("home", homePublic, inside)))
	ports := map[uint16]bool{
		visitor.Port(InboundForward, 0):                   true,
		visitor.NetworkPort("home", InboundForward, 0):    true,
		visitor.NetworkPort("home", InboundForward, 1):    true,
		visitor.NetworkPort("home", InboundForwardUDP, 0): true,
	}
	if len(ports) != 4 || ports[0] || visitor.Port(InboundForward, 1) != 0 || visitor.Port(InboundForwardUDP, 0) != 0 ||
		visitor.NetworkPort("home", InboundForward, 2) != 0 || visitor.NetworkPort("office", InboundForward, 0) != 0 {
		t.Fatal(ports)
	}

	web := &http.Client{Timeout: 20 * time.Second, Transport: &http.Transport{DisableKeepAlives: true}}
	get := func(port uint16) ([]byte, error) {
		response, err := web.Get(fmt.Sprintf("http://127.0.0.1:%d/", port))
		if err != nil {
			return nil, err
		}
		defer response.Body.Close()
		return io.ReadAll(response.Body)
	}
	// The gateway tells the server that it is there after it has started.
	var body []byte
	for begin := time.Now(); ; time.Sleep(100 * time.Millisecond) {
		if body, err = get(visitor.NetworkPort("home", InboundForward, 1)); err == nil {
			break
		} else if time.Since(begin) > 20*time.Second {
			t.Fatal(err)
		}
	}
	if digest := fmt.Sprintf("%x", sha256.Sum256(body)); digest != os.Getenv("KANADE_TEST_SHA256") {
		t.Fatal(len(body), digest)
	}
	if body, err := get(visitor.NetworkPort("home", InboundForward, 0)); err == nil {
		t.Fatalf("not allowed: %q", body)
	}

	packets, err := net.Dial("udp", fmt.Sprintf("127.0.0.1:%d", visitor.NetworkPort("home", InboundForwardUDP, 0)))
	if err != nil {
		t.Fatal(err)
	}
	defer packets.Close()
	sent, got := bytes.Repeat([]byte("kanade"), 100), make([]byte, 2000)
	for range 20 {
		packets.Write(sent)
		packets.SetReadDeadline(time.Now().Add(time.Second))
		if n, err := packets.Read(got); err == nil {
			if !bytes.Equal(got[:n], sent) {
				t.Fatalf("%q", got[:n])
			}
			return
		}
	}
	t.Fatal("no answer")
}

// connect returns connections to the forward that have sent nothing.
func connect(t *testing.T, client *Client, count int) []net.Conn {
	t.Helper()
	all := make([]net.Conn, count)
	for i := range all {
		connection, err := net.Dial("tcp", fmt.Sprintf("127.0.0.1:%d", client.Port(InboundForward, 0)))
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { connection.Close() })
		connection.SetDeadline(time.Now().Add(time.Minute))
		all[i] = connection
	}
	return all
}

// open returns connections that each have got the start of an answer of 4 MB,
// which is larger than what fits into the buffers of the system.
func open(t *testing.T, client *Client, count int) []net.Conn {
	t.Helper()
	all := connect(t, client, count)
	for _, connection := range all {
		// Some systems would take several megabytes that nobody reads.
		connection.(*net.TCPConn).SetReadBuffer(8192)
		if _, err := io.WriteString(connection, "GET / HTTP/1.0\r\n\r\n"); err != nil {
			t.Fatal(err)
		}
		if _, err := io.ReadFull(connection, make([]byte, 100)); err != nil {
			t.Fatal(err)
		}
	}
	return all
}

// cut sees that a connection does not end as if the answer were complete.
func cut(t *testing.T, connection net.Conn) {
	t.Helper()
	if _, err := io.Copy(io.Discard, connection); err == nil || errors.Is(err, os.ErrDeadlineExceeded) {
		t.Fatalf("not cut: %v", err)
	}
}

func TestRelease(t *testing.T) {
	website, err := url.Parse(os.Getenv("KANADE_TEST_URL"))
	if err != nil {
		t.Fatal(err)
	}
	client := start(t, builder(t).
		Proxy(NewInbounds().Forward(Forward{Target: website.Host})).
		Limits(Limits{Connections: 20, IdleTimeout: time.Hour, Memory: 4 << 30}))
	for range 3 {
		before := client.Stats()
		all := append(open(t, client, 3), connect(t, client, 17)...)
		// They are there when the client has accepted them.
		for start := time.Now(); client.Stats().Connections < 20 && time.Since(start) < 5*time.Second; {
			time.Sleep(10 * time.Millisecond)
		}
		stats := client.Stats()
		if stats.Connections != 20 || stats.Buffered == 0 || stats.Received <= before.Received || stats.Sent != before.Sent+3*18 {
			t.Fatalf("%+v", stats)
		}
		if stats.Memory == 0 || stats.MemoryLimit != 4<<30 {
			t.Fatalf("%+v", stats)
		}
		if count := client.Release(time.Hour); count != 0 {
			t.Fatal(count)
		}
		if count := client.Release(0); count != 20 {
			t.Fatal(count)
		}
		stats = client.Stats()
		if stats.Connections != 0 || stats.Buffered != 0 || stats.Closed != before.Closed+20 {
			t.Fatalf("%+v", stats)
		}
		for _, connection := range all {
			cut(t, connection)
		}
	}

	// One more takes the place of another, all of which are quiet by then.
	connect(t, client, 20)
	time.Sleep(2500 * time.Millisecond)
	open(t, client, 1)
	if stats := client.Stats(); stats.Connections != 20 || stats.Closed != 61 || stats.Refused != 0 {
		t.Fatalf("%+v", stats)
	}
	client.Stop()
	if stats := client.Stats(); stats != (Stats{}) || client.Release(0) != 0 {
		t.Fatalf("%+v", stats)
	}
}

// Chromium takes 15 MB that nobody reads, and then nothing more for anybody
// until some of them are closed or have read enough.
func TestSomeDoNotRead(t *testing.T) {
	var lock sync.Mutex
	var log strings.Builder
	SetLog(LogDebug, func(level LogLevel, message string) {
		lock.Lock()
		defer lock.Unlock()
		fmt.Fprintln(&log, time.Now().Format("05.000"), level, message)
	})
	t.Cleanup(func() {
		SetLog(LogError, nil)
		if t.Failed() {
			t.Log(log.String())
		}
	})
	stops := func(net.Conn) {}
	slow := func(connection net.Conn) {
		for some := make([]byte, 10_000); ; time.Sleep(100 * time.Millisecond) {
			if _, err := connection.Read(some); err != nil {
				return
			}
		}
	}
	for name, read := range map[string]func(net.Conn){"at all": stops, "fast enough": slow} {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			someDoNotRead(t, read)
		})
	}
}

func someDoNotRead(t *testing.T, read func(net.Conn)) {
	const size = 20 << 20
	target, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer target.Close()
	go func() {
		for {
			connection, err := target.Accept()
			if err != nil {
				return
			}
			go func() {
				defer connection.Close()
				connection.Write(make([]byte, size))
			}()
		}
	}()
	client := start(t, builder(t).Proxy(NewInbounds().Forward(Forward{Target: target.Addr().String()})))
	begin := time.Now()
	for _, connection := range connect(t, client, 4) {
		go read(connection)
	}
	time.Sleep(time.Second)
	reads := connect(t, client, 1)[0]
	if got, err := io.Copy(io.Discard, reads); err != nil || got != size {
		t.Fatal(got, err, client.Stats())
	}
	stats := client.Stats()
	t.Logf("%v, %+v", time.Since(begin), stats)
	if stats.Closed == 0 || stats.Closed > 4 {
		t.Fatal("closed the wrong number")
	}
}

func TestStopWhileInUse(t *testing.T) {
	nowhere := Forward{Target: "127.0.0.1:9"}
	inbounds := NewInbounds().Socks5(Socks5{}).Forward(nowhere).ForwardUDP(nowhere)
	client := start(t, builder(t).Proxy(inbounds).Loss(B2onRecovery))
	for _, kind := range []Inbound{InboundSocks5, InboundForward, InboundForwardUDP} {
		if client.Port(kind, 0) == 0 || client.Port(kind, 1) != 0 || client.Port(kind, -1) != 0 {
			t.Fatal(kind)
		}
	}
	taken := NewInbounds().Socks5(Socks5{Port: client.Port(InboundSocks5, 0)})
	expect(t, builder(t).Proxy(taken), CannotListen)

	var checks sync.WaitGroup
	for range 8 {
		checks.Add(1)
		go func() {
			defer checks.Done()
			for {
				if err := client.Check(5 * time.Second); err == ErrStopped {
					return
				} else if err != nil {
					t.Error(err)
					return
				}
			}
		}()
	}
	time.Sleep(100 * time.Millisecond)
	client.Stop()
	client.Stop()
	checks.Wait()
	if client.Port(InboundSocks5, 0) != 0 {
		t.Fatal("still has a port")
	}
}
