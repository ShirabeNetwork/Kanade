package kanade

import (
	"errors"
	"fmt"
	"io"
	"net"
	"net/url"
	"os"
	"strconv"
	"sync"
	"testing"
	"time"
)

func config(t *testing.T) Config {
	port, err := strconv.ParseUint(os.Getenv("KANADE_PORT"), 10, 16)
	if err != nil {
		t.Skip("scripts/ffi.py runs this")
	}
	return Config{
		Server: Server{
			Name: os.Getenv("KANADE_SERVER"), Port: uint16(port),
			Username: os.Getenv("KANADE_USERNAME"), Password: os.Getenv("KANADE_PASSWORD"),
			IP: os.Getenv("KANADE_IP"), CA: os.Getenv("KANADE_CA"),
		},
		Libcronet: os.Getenv("KANADE_LIBCRONET"),
		Socks5:    []Socks5{{}},
	}
}

func expect(t *testing.T, config Config, status Status) {
	t.Helper()
	client, err := Start(config, 10*time.Second)
	var failure *Error
	if client != nil || !errors.As(err, &failure) || failure.Status != status || failure.Message == "" {
		t.Fatalf("%v instead of status %d", err, status)
	}
}

func TestErrors(t *testing.T) {
	expect(t, Config{}, InvalidConfig)
	expect(t, Config{File: "nowhere.toml"}, InvalidConfig)
	expect(t, Config{Link: "kanade://nobody"}, InvalidConfig)

	good := config(t)
	bad := good
	bad.Server.IP = "a.example"
	expect(t, bad, InvalidArgument)
	bad = good
	bad.Forward = []Forward{{Target: "nowhere"}}
	expect(t, bad, InvalidArgument)
	bad = good
	bad.Limits.Memory = 1000
	expect(t, bad, InvalidArgument)
	bad = good
	bad.Server.Password = "wrong"
	expect(t, bad, Refused)
	bad = good
	bad.Libcronet = "nowhere.so"
	expect(t, bad, NoLibcronet)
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
	config := config(t)
	website, err := url.Parse(os.Getenv("KANADE_TEST_URL"))
	if err != nil {
		t.Fatal(err)
	}
	config.Forward = []Forward{{Target: website.Host}}
	config.Limits = Limits{Connections: 20, IdleTimeout: time.Hour, Memory: 4 << 30}
	client, err := Start(config, 10*time.Second)
	if err != nil {
		t.Fatal(err)
	}
	defer client.Stop()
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
	config := config(t)
	config.Forward = []Forward{{Target: target.Addr().String()}}
	client, err := Start(config, 10*time.Second)
	if err != nil {
		t.Fatal(err)
	}
	defer client.Stop()
	start := time.Now()
	for _, connection := range connect(t, client, 4) {
		go read(connection)
	}
	time.Sleep(time.Second)
	reads := connect(t, client, 1)[0]
	if got, err := io.Copy(io.Discard, reads); err != nil || got != size {
		t.Fatal(got, err, client.Stats())
	}
	stats := client.Stats()
	t.Logf("%v, %+v", time.Since(start), stats)
	if stats.Closed == 0 || stats.Closed > 4 {
		t.Fatal("closed the wrong number")
	}
}

func TestStopWhileInUse(t *testing.T) {
	config := config(t)
	config.Forward = []Forward{{Target: "127.0.0.1:9"}}
	config.ForwardUDP = []Forward{{Target: "127.0.0.1:9"}}
	config.Loss = B2onRecovery
	client, err := Start(config, 10*time.Second)
	if err != nil {
		t.Fatal(err)
	}
	for _, kind := range []Inbound{InboundSocks5, InboundForward, InboundForwardUDP} {
		if client.Port(kind, 0) == 0 || client.Port(kind, 1) != 0 || client.Port(kind, -1) != 0 {
			t.Fatal(kind)
		}
	}
	taken := config
	taken.Socks5 = []Socks5{{Port: client.Port(InboundSocks5, 0)}}
	expect(t, taken, CannotListen)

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
