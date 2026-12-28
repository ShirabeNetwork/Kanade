package kanade

import (
	"errors"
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
	bad.Server.Password = "wrong"
	expect(t, bad, Refused)
	bad = good
	bad.Libcronet = "nowhere.so"
	expect(t, bad, NoLibcronet)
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
