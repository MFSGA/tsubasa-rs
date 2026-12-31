// Local application fixture using the pinned release's public relay API.
package main

import (
	"bytes"
	"context"
	"errors"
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
	if len(os.Args) > 3 && (os.Args[3] == "lanes" || os.Args[3] == "quick" || os.Args[3] == "rest") {
		cfg.Paths = 2
	}
	if len(os.Args) > 3 && (os.Args[3] == "rpc" || os.Args[3] == "series" || os.Args[3] == "migrate" || os.Args[3] == "bursts" || os.Args[3] == "retain" || cfg.Paths == 2) {
		runMigration(ctx, server, sock, addr, cfg, os.Args[3])
		return
	}
	udp := len(os.Args) > 3
	brief := udp && os.Args[3] == "brief"
	mixed := udp && os.Args[3] == "mixed"
	if udp {
		cfg.CC = os.Args[3] == "inline" || brief || mixed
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
	var counts [4]int
	var last [4]int64
	var first, longest, big [4]int64
	workers := 4
	if mixed {
		workers = 8
	}
	for j := 0; j < workers; j++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			if udp && (!mixed || j >= 4) {
				j := j % 4
				st, e := c.OpenUDP("echo.test:7")
				check(e)
				defer st.Close()
				if brief {
					for i := 0; i < 16; i++ {
						check(st.SendDatagram(bytes.Repeat([]byte{byte(16*j + i)}, 512)))
					}
					check(st.SetReadDeadline(t.Add(1100 * time.Millisecond)))
					var seen [16]bool
					for {
						data, e := st.ReadDatagram()
						if errors.Is(e, os.ErrDeadlineExceeded) {
							return
						}
						check(e)
						n := int(^data[0])
						if n/16 != j || seen[n%16] || !bytes.Equal(data, bytes.Repeat([]byte{data[0]}, 512)) {
							panic("invalid brief echo")
						}
						seen[n%16] = true
						counts[j]++
						last[j] = time.Since(t).Microseconds()
					}
				}
				if mixed {
					time.Sleep(time.Until(t.Add(8 * time.Millisecond)))
				}
				for i := 0; i < 16; i++ {
					start := time.Now()
					payload := bytes.Repeat([]byte{byte(16*j + i)}, 512)
					check(st.SendDatagram(payload))
					check(st.SetReadDeadline(time.Now().Add(4 * time.Second)))
					data, e := st.ReadDatagram()
					check(e)
					if mixed {
						last[j] = time.Since(t).Microseconds()
						if i == 0 {
							first[j] = last[j]
						}
						longest[j] = max(longest[j], time.Since(start).Microseconds())
					}
					if !bytes.Equal(data, bytes.Repeat([]byte{^payload[0]}, 512)) {
						panic("datagram mismatch")
					}
				}
				return
			}
			open := c.OpenStream
			if j == 3 && os.Getenv("TSUBASA_TEST_LAST") != "" {
				open = c.Last().(interface{ OpenStream(string) (net.Conn, error) }).OpenStream
			}
			st, e := open("echo.test:7")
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
			big[j] = time.Since(t).Microseconds()
			if !bytes.Equal(got, data) {
				panic(fmt.Sprintf("stream %d mismatch %d", j, len(got)))
			}
		}()
	}
	wg.Wait()
	if mixed {
		fmt.Println("verified", 8, 294912, time.Since(t).Microseconds(), max(big[0], big[1], big[2], big[3]), min(first[0], first[1], first[2], first[3]), max(last[0], last[1], last[2], last[3]), max(longest[0], longest[1], longest[2], longest[3]))
		return
	}
	if brief {
		fmt.Println("verified", 4, (counts[0]+counts[1]+counts[2]+counts[3])*512, max(last[0], last[1], last[2], last[3]))
		return
	}
	if udp {
		fmt.Println("verified", 4, 4*16*512, time.Since(t).Microseconds())
		return
	}
	fmt.Println("verified", 4, 4*65536, time.Since(t).Microseconds())
}
