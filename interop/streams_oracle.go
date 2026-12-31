// Local application fixture using the pinned release's public relay API.
package main

import (
	"bytes"
	"context"
	"fmt"
	"io"
	"net"
	"os"
	"sync"
	"time"

	"github.com/AFK-in-RL/tsubasa/relay"
)

func check(err error) {
	if err != nil {
		panic(err)
	}
}
func main() {
	ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
	defer cancel()
	server := os.Args[1] == "server"
	addr, err := net.ResolveUDPAddr("udp4", os.Args[2])
	check(err)
	if !addr.IP.IsLoopback() {
		panic("local fixture")
	}
	bind := addr
	if !server {
		bind = &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1)}
	}
	sock, err := net.ListenUDP("udp4", bind)
	check(err)
	defer sock.Close()
	cfg := relay.Config{PSK: bytes.Repeat([]byte{42}, 32), MaxWire: 1452, Streams: true}
	if len(os.Args) > 3 && (os.Args[3] == "lanes" || os.Args[3] == "quick") {
		cfg.Paths = 2
	}
	if len(os.Args) > 3 && (os.Args[3] == "migrate" || os.Args[3] == "bursts" || cfg.Paths == 2) {
		runMigration(ctx, server, sock, addr, cfg, os.Args[3] == "bursts" || os.Args[3] == "quick")
		return
	}
	udp := len(os.Args) > 3
	if udp {
		cfg.CC = os.Args[3] == "inline"
	}
	if server {
		ud, e := net.ListenPacket("udp4", "127.0.0.1:0")
		check(e)
		defer ud.Close()
		go func() {
			var buf [2048]byte
			for {
				n, peer, e := ud.ReadFrom(buf[:])
				if e != nil {
					return
				}
				for i := range buf[:n] {
					buf[i] ^= 255
				}
				if _, e = ud.WriteTo(buf[:n], peer); e != nil {
					return
				}
			}
		}()
		// Route only our fixture address to a local, byte-checking echo service.
		ep, err := net.Listen("tcp4", "127.0.0.1:0")
		check(err)
		defer ep.Close()
		go func() {
			for {
				c, e := ep.Accept()
				if e != nil {
					return
				}
				go func() {
					defer c.Close()
					data, e := io.ReadAll(io.LimitReader(c, 65537))
					check(e)
					if len(data) != 65536 {
						panic(fmt.Sprintf("unexpected length %d", len(data)))
					}
					for i := range data {
						data[i] ^= 255
					}
					_, e = c.Write(data)
					check(e)
				}()
			}
		}()
		cfg.Dial = func(ctx context.Context, network, addr string) (net.Conn, error) {
			if network == "udp" && addr == "echo.test:7" {
				return (&net.Dialer{}).DialContext(ctx, "udp4", ud.LocalAddr().String())
			}
			if network != "tcp" || addr != "echo.test:7" {
				return nil, fmt.Errorf("unexpected target %s %s", network, addr)
			}
			return (&net.Dialer{}).DialContext(ctx, "tcp4", ep.Addr().String())
		}
		check(relay.NewServer(sock, &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1), Port: 9}, cfg).Run(ctx))
		return
	}
	c := relay.NewClient(sock, addr, cfg, 0)
	check(c.Start(ctx))
	if !c.StreamsAvailable() {
		panic("streams not negotiated")
	}
	t := time.Now()
	var wg sync.WaitGroup
	for j := 0; j < 4; j++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			if udp {
				st, e := c.OpenUDP("echo.test:7")
				check(e)
				defer st.Close()
				for i := 0; i < 16; i++ {
					payload := bytes.Repeat([]byte{byte(16*j + i)}, 512)
					check(st.SendDatagram(payload))
					check(st.SetReadDeadline(time.Now().Add(4 * time.Second)))
					data, e := st.ReadDatagram()
					check(e)
					if !bytes.Equal(data, bytes.Repeat([]byte{^payload[0]}, 512)) {
						panic("datagram mismatch")
					}
				}
				return
			}
			st, e := c.OpenStream("echo.test:7")
			check(e)
			defer st.Close()
			data := make([]byte, 65536)
			for i := range data {
				data[i] = byte((31*i + 7*j) % 251)
			}
			_, e = st.Write(data)
			check(e)
			check(st.(interface{ CloseWrite() error }).CloseWrite())
			for i := range data {
				data[i] ^= 255
			}
			got, e := io.ReadAll(io.LimitReader(st, 65537))
			check(e)
			if !bytes.Equal(got, data) {
				panic(fmt.Sprintf("stream %d mismatch %d", j, len(got)))
			}
		}()
	}
	wg.Wait()
	if udp {
		fmt.Println("verified", 4, 4*16*512, time.Since(t).Microseconds())
		return
	}
	fmt.Println("verified", 4, 4*65536, time.Since(t).Microseconds())
}
