// A SOCKS5 proxy on a free port until you press Enter. The settings come from
// the environment, see ffi/c/examples/example.c.
package main

import (
	"fmt"
	"log"
	"os"
	"strconv"
	"time"

	kanade "github.com/ShirabeNetwork/Kanade/ffi/go"
)

func main() {
	kanade.SetLog(kanade.LogInfo, func(level kanade.LogLevel, message string) {
		log.Printf("[%d] %s", level, message)
	})
	port, _ := strconv.ParseUint(os.Getenv("KANADE_PORT"), 10, 16)
	client, err := kanade.NewBuilder().
		Server(kanade.Server{
			Name:     os.Getenv("KANADE_SERVER"),
			Port:     uint16(port),
			Username: os.Getenv("KANADE_USERNAME"),
			Password: os.Getenv("KANADE_PASSWORD"),
			IP:       os.Getenv("KANADE_IP"),
			CA:       os.Getenv("KANADE_CA"),
		}).
		Libcronet(os.Getenv("KANADE_LIBCRONET")).
		Proxy(kanade.NewInbounds().Socks5(kanade.Socks5{})).
		Start(10 * time.Second)
	if err != nil {
		log.Fatal(err)
	}
	fmt.Printf("SOCKS5 on 127.0.0.1:%d\n", client.Port(kanade.InboundSocks5, 0))
	fmt.Scanln()
	client.Stop()
	fmt.Println("stopped")
}
