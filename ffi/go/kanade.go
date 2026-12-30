// Package kanade runs a kanade client inside of a program: a SOCKS5 proxy, or
// ports that lead to one target each, whose traffic goes through a server.
//
// Experimental: this may still change in incompatible ways before 1.0.
//
// It needs cgo and the library libkanade with libcronet next to it, which come
// with every release of kanade. Tell the linker where they are, and where the
// program will find them:
//
//	CGO_LDFLAGS="-L/path/to/lib -Wl,-rpath,/path/to/lib" go build
//
// On Linux and Windows it also finds them in its own directory.
package kanade

/*
#cgo LDFLAGS: -lkanade
#cgo linux LDFLAGS: -Wl,-rpath,$ORIGIN
#include <stdlib.h>
#include "kanade.h"

extern void kanadeGoLog(void *context, kanade_log_level level, char *message);

static void set_log(kanade_log_level level, int on) {
	kanade_set_log(level, on ? (kanade_log_function)kanadeGoLog : NULL, NULL);
}
*/
import "C"

import (
	"errors"
	"fmt"
	"math"
	"sync"
	"time"
	"unsafe"
)

// Loss is what makes uploads survive packet loss.
type Loss int

const (
	B2on         Loss = 0
	B2onRecovery Loss = 1
)

// Server is a server and a login.
type Server struct {
	// Name is its domain name, which is also the name in its certificate.
	Name string
	// Port is 443 if it is 0.
	Port     uint16
	Username string
	Password string
	// IP, if set, is what to connect to instead of resolving the name.
	IP string
	// SNI, if set, is the name in the certificate, for a server that is
	// reached at another one, such as a relay.
	SNI string
	// CA, if set, is a PEM file with the only root certificates to trust.
	CA string
}

// Socks5 is a SOCKS5 proxy for TCP and UDP.
type Socks5 struct {
	// Address is the IP address to listen on, 127.0.0.1 if it is empty.
	// Everybody who can reach it can use the server, also the other programs
	// and users of the computer.
	Address string
	// Port 0 lets the system choose, see Client.Port.
	Port uint16
	// With these, applications have to log in.
	Username string
	Password string
}

// Forward is a port that leads to one target.
type Forward struct {
	// Address and Port are as for Socks5.
	Address string
	Port    uint16
	// Target is a name or an address with a port as the server sees it, such
	// as "example.net:22".
	Target string
}

// Limits are for a device with little memory. A client that comes to one closes
// connections and UDP flows, those that have been quiet the longest first, and
// applications see that they have been cut. 0 leaves what File says, or else no
// limit, except that iOS sets one for the memory.
type Limits struct {
	// Connections is the most of both at once. One more takes the place of a
	// quiet one, or is refused if there is none.
	Connections uint32
	// IdleTimeout closes those without a byte in either direction for so long.
	IdleTimeout time.Duration
	// Memory is what the process may use, in bytes, at least 16 MiB. This is
	// about everything in it, but only connections can be closed.
	Memory uint64
}

// Config is what a client needs: a server, from any of File, Link and Server,
// and something to listen on.
type Config struct {
	// File is a configuration file of kanade-client. It is the only way to
	// private networks for now. The other settings change it further.
	File string
	// Link is a kanade:// link with a server.
	Link   string
	Server Server
	Loss   Loss
	Limits Limits
	// Libcronet is the shared library, by default the one next to libkanade.
	// It becomes a part of the process, so never take the path from somebody
	// you do not trust.
	Libcronet string

	Socks5     []Socks5
	Forward    []Forward
	ForwardUDP []Forward
}

// Status says what went wrong.
type Status int

const (
	// InvalidArgument is a setting that is not what it should be.
	InvalidArgument Status = 1
	// InvalidConfig is a setting that is missing or wrong.
	InvalidConfig Status = 2
	// CannotListen most likely means that the port is taken.
	CannotListen Status = 3
	// NoLibcronet means that it is not there or does not start.
	NoLibcronet Status = 4
	// Unreachable is a server that does not answer or has another certificate.
	Unreachable Status = 5
	// Refused is a server that does not accept the login or is not a kanade
	// server. Servers do not tell which.
	Refused Status = 6
	// Internal is a mistake in the library.
	Internal Status = 7
)

// Error is what all functions here return. The message is for people, never
// contains the password, and may change.
type Error struct {
	Status  Status
	Message string
}

func (e *Error) Error() string { return "kanade: " + e.Message }

// ErrStopped is what a client that has been stopped returns.
var ErrStopped = errors.New("kanade: the client has been stopped")

// Inbound is a kind of listener.
type Inbound int

const (
	InboundSocks5     Inbound = 0
	InboundForward    Inbound = 1
	InboundForwardUDP Inbound = 2
)

// Version is the version of the library.
func Version() string { return C.GoString(C.kanade_version()) }

// Client is a running client. All methods may be called at any time and from
// any goroutine.
type Client struct {
	lock   sync.RWMutex
	client *C.kanade_client
}

// Start starts a client and sees that the server answers and accepts the
// login, for up to timeout. With 0 it does not ask the server; the client then
// connects when an application first needs it. A client connects again by
// itself whenever the network comes back.
//
// It has to be stopped, or it runs until the program ends.
func Start(config Config, timeout time.Duration) (*Client, error) {
	if version := C.kanade_api_version(); version != C.KANADE_API_VERSION {
		return nil, &Error{Internal, fmt.Sprintf("libkanade has version %d of the interface instead of %d", version, C.KANADE_API_VERSION)}
	}
	settings, err := config.build()
	if err != nil {
		return nil, err
	}
	defer C.kanade_config_free(settings)
	client := &Client{}
	var message *C.char
	if err := result(C.kanade_start(settings, milliseconds(timeout), &client.client, &message), message); err != nil {
		return nil, err
	}
	return client, nil
}

// Check sees whether the server answers and accepts the login now.
func (c *Client) Check(timeout time.Duration) error {
	c.lock.RLock()
	defer c.lock.RUnlock()
	if c.client == nil {
		return ErrStopped
	}
	var message *C.char
	return result(C.kanade_check(c.client, milliseconds(timeout), &message), message)
}

// Port is the port of the listener with this index among those of its kind, in
// the order of the configuration. It is 0 if there is none.
func (c *Client) Port(kind Inbound, index int) uint16 {
	c.lock.RLock()
	defer c.lock.RUnlock()
	if index < 0 {
		return 0
	}
	return uint16(C.kanade_port(c.client, C.kanade_inbound(kind), C.size_t(index)))
}

// Stats is what a client does and holds at the moment.
type Stats struct {
	// Connections and Flows are the open TCP connections and UDP flows of
	// applications.
	Connections, Flows uint64
	// Buffered is the memory in their buffers. What Chromium has received and
	// an application has not taken yet is not in here.
	Buffered uint64
	// Sent and Received are the bytes that applications have sent and got
	// since the start.
	Sent, Received uint64
	// Closed are the connections and flows that a limit or Release has closed.
	Closed uint64
	// Refused are those that a limit has kept from opening.
	Refused uint64
	// Memory is what the whole process uses, as the system counts it, and
	// MemoryLimit how much that may become. 0 if it is not known.
	Memory, MemoryLimit uint64
}

// Stats is quick. All of it is 0 after Stop.
func (c *Client) Stats() Stats {
	c.lock.RLock()
	defer c.lock.RUnlock()
	var s C.kanade_stats
	s.size = C.size_t(unsafe.Sizeof(s))
	// Only fails without a client.
	C.kanade_get_stats(c.client, &s)
	return Stats{
		Connections: uint64(s.connections),
		Flows:       uint64(s.flows),
		Buffered:    uint64(s.buffered),
		Sent:        uint64(s.sent),
		Received:    uint64(s.received),
		Closed:      uint64(s.closed),
		Refused:     uint64(s.refused),
		Memory:      uint64(s.memory),
		MemoryLimit: uint64(s.memory_limit),
	}
}

// Release closes the TCP connections and UDP flows without a byte in either
// direction for this long, or all of them with 0, and returns how many there
// were. It is for when the system says that memory is low; when it returns,
// theirs is free. Applications see connections that were cut and usually open
// new ones: the ports stay open, and so does the connection to the server.
func (c *Client) Release(quiet time.Duration) int {
	c.lock.RLock()
	defer c.lock.RUnlock()
	return int(C.kanade_release(c.client, milliseconds(quiet)))
}

// Stop ends the client. When it returns, the ports are free and all
// connections are closed. Stopping it again does nothing.
func (c *Client) Stop() {
	c.lock.Lock()
	defer c.lock.Unlock()
	C.kanade_stop(c.client)
	c.client = nil
}

func milliseconds(timeout time.Duration) C.uint32_t {
	// What is less than a millisecond is not nothing.
	ms := (timeout + time.Millisecond - 1) / time.Millisecond
	return C.uint32_t(min(max(ms, 0), math.MaxUint32))
}

func result(status C.kanade_status, message *C.char) error {
	if status == C.KANADE_OK {
		return nil
	}
	text := "a setting is not what it should be"
	if message != nil {
		text = C.GoString(message)
		C.kanade_string_free(message)
	}
	return &Error{Status(status), text}
}

// build returns the settings as the library wants them, to be freed.
func (c *Config) build() (settings *C.kanade_config, err error) {
	var texts []*C.char
	// NULL for what is not set.
	text := func(text string) *C.char {
		if text == "" {
			return nil
		}
		copied := C.CString(text)
		texts = append(texts, copied)
		return copied
	}
	set := func(what string, status C.kanade_status) {
		if err == nil && status != C.KANADE_OK {
			err = &Error{Status(status), what + " is not what it should be"}
		}
	}
	defer func() {
		for _, text := range texts {
			C.free(unsafe.Pointer(text))
		}
		if err != nil {
			C.kanade_config_free(settings)
			settings = nil
		}
	}()

	if c.File == "" {
		settings = C.kanade_config_new()
	} else {
		var message *C.char
		if err := result(C.kanade_config_load(text(c.File), &settings, &message), message); err != nil {
			return nil, err
		}
	}
	if c.Link != "" {
		var message *C.char
		if err := result(C.kanade_config_set_link(settings, text(c.Link), &message), message); err != nil {
			return settings, err
		}
	}
	if s := c.Server; s.Name != "" {
		if s.Port == 0 {
			s.Port = 443
		}
		set("the server", C.kanade_config_set_server(settings, text(s.Name), C.uint16_t(s.Port), text(s.Username), text(s.Password)))
	}
	if c.Server.IP != "" {
		set("the server's IP address", C.kanade_config_set_server_ip(settings, text(c.Server.IP)))
	}
	if c.Server.SNI != "" {
		set("the server's SNI", C.kanade_config_set_server_sni(settings, text(c.Server.SNI)))
	}
	if c.Server.CA != "" {
		set("the server's CA", C.kanade_config_set_server_ca(settings, text(c.Server.CA)))
	}
	if c.Loss != B2on {
		set("the loss strategy", C.kanade_config_set_loss(settings, C.kanade_loss(c.Loss)))
	}
	if c.Limits.Connections != 0 {
		set("the limit of connections", C.kanade_config_set_max_connections(settings, C.uint32_t(c.Limits.Connections)))
	}
	if c.Limits.IdleTimeout != 0 {
		set("the idle timeout", C.kanade_config_set_idle_timeout(settings, milliseconds(c.Limits.IdleTimeout)))
	}
	if c.Limits.Memory != 0 {
		set("the memory limit", C.kanade_config_set_memory_limit(settings, C.uint64_t(c.Limits.Memory)))
	}
	if c.Libcronet != "" {
		set("the path of libcronet", C.kanade_config_set_libcronet(settings, text(c.Libcronet)))
	}
	local := func(address string) *C.char {
		if address == "" {
			address = "127.0.0.1"
		}
		return text(address)
	}
	for _, s := range c.Socks5 {
		set("a SOCKS5 proxy", C.kanade_config_add_socks5(settings, local(s.Address), C.uint16_t(s.Port), text(s.Username), text(s.Password)))
	}
	for _, f := range c.Forward {
		set("a forward", C.kanade_config_add_forward(settings, local(f.Address), C.uint16_t(f.Port), text(f.Target)))
	}
	for _, f := range c.ForwardUDP {
		set("a UDP forward", C.kanade_config_add_forward_udp(settings, local(f.Address), C.uint16_t(f.Port), text(f.Target)))
	}
	return settings, err
}

// LogLevel is how important a message is.
type LogLevel int

const (
	LogError LogLevel = 1
	LogWarn  LogLevel = 2
	LogInfo  LogLevel = 3
	// LogDebug names the targets that applications connect to.
	LogDebug LogLevel = 4
)

var logging struct {
	sync.RWMutex
	function func(LogLevel, string)
}

// SetLog hands every message up to level to function, for all clients. nil,
// the default, logs nothing. The function is called from several goroutines at
// once, must return soon and must not call this package.
func SetLog(level LogLevel, function func(level LogLevel, message string)) {
	logging.Lock()
	logging.function = function
	logging.Unlock()
	on := C.int(0)
	if function != nil {
		on = 1
	}
	C.set_log(C.kanade_log_level(level), on)
}
