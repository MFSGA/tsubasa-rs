// A same-service re-handshake uses two additional identical entries in the
// public multi-client. The test relay checks the actual session IDs on wire.
package main

import (
	"context"
	"fmt"
	"github.com/AFK-in-RL/tsubasa/relay"
	"io"
	"net"
	"sync"
	"sync/atomic"
	"time"
)

const flows = 16
const perFlow = 512 << 10
const totalBytes = flows * perFlow

func sample(j, n int) byte { return byte((j*7 + n*31 + (n>>8)*19) % 251) }

func duplex(c net.Conn, expected int) {
	defer c.Close()
	var buf [16384]byte
	total := 0
	for {
		n, err := c.Read(buf[:])
		if n > 0 {
			total += n
			for i := 0; i < n; i++ {
				buf[i] = ^buf[i]
			}
			_, e := c.Write(buf[:n])
			check(e)
		}
		if err != nil {
			if err != io.EOF || total != expected && !(expected == 0 && (total == perFlow || total == 16*1024)) {
				panic(fmt.Sprint("unexpected stream close ", total, " ", err))
			}
			return
		}
	}
}

func runMigration(ctx context.Context, server bool, sock *net.UDPConn, addr *net.UDPAddr, cfg relay.Config, mode string) {
	bursts := mode == "rest" || mode == "quick" || mode == "bursts" || mode == "retain"
	concurrent := mode == "rpc"
	if server {
		local, e := net.Listen("tcp4", "127.0.0.1:0")
		check(e)
		defer local.Close()
		go func() {
			for {
				c, e := local.Accept()
				if e != nil {
					return
				}
				expected := perFlow
				if mode == "retain" {
					expected = 16 * (72 << 10)
				}
				if concurrent {
					expected = 0
				}
				if bursts && cfg.Paths == 2 {
					expected = 16 * 1024
				}
				go duplex(c, expected)
			}
		}()
		cfg.Dial = func(ctx context.Context, network, addr string) (net.Conn, error) {
			if network != "tcp" || addr != "echo.test:7" {
				return nil, fmt.Errorf("invalid test endpoint")
			}
			return (&net.Dialer{}).DialContext(ctx, "tcp4", local.Addr().String())
		}
		check(relay.NewServer(sock, &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1), Port: 9}, cfg).Run(ctx))
		return
	}
	milestones := []int64{totalBytes / 4, totalBytes * 2 / 3}
	limits := []int{288 << 10, 480 << 10, perFlow}
	if mode == "series" {
		milestones = []int64{flows * 80 << 10, flows * 160 << 10, flows * 240 << 10, flows * 320 << 10, flows * 400 << 10}
		limits = []int{112 << 10, 192 << 10, 272 << 10, 352 << 10, 432 << 10, perFlow}
	}
	var c *relay.Client
	if cfg.Paths == 2 || bursts || concurrent {
		c = relay.NewClient(sock, addr, cfg, 0)
	} else {
		servers := make([]*net.UDPAddr, len(limits))
		for i := range servers {
			servers[i] = addr
		}
		c = relay.NewMultiClient(sock, servers, cfg, 0)
	}
	check(c.Start(ctx))
	if !c.StreamsAvailable() {
		panic("missing Streams")
	}
	if bursts {
		st, err := c.OpenStream("echo.test:7")
		check(err)
		defer st.Close()
		check(st.SetDeadline(time.Now().Add(40 * time.Second)))
		length := 32768
		if mode == "retain" {
			length = 72 << 10
		}
		if cfg.Paths == 2 {
			length = 1024
		}
		size := 16 * length
		payload, reply := make([]byte, length), make([]byte, length)
		var times []int64
		for off := 0; off < size; off += length {
			for j := range payload {
				payload[j] = sample(0, off+j)
			}
			now := time.Now()
			n, e := st.Write(payload[:])
			check(e)
			if n != length {
				panic("short write")
			}
			if off+length == size {
				check(st.(interface{ CloseWrite() error }).CloseWrite())
			}
			_, e = io.ReadFull(st, reply[:])
			check(e)
			times = append(times, time.Since(now).Microseconds())
			for j, v := range reply {
				if v != ^payload[j] {
					panic("wrong reply")
				}
			}
			if mode == "retain" && off+length == size/2 {
				time.Sleep(2500 * time.Millisecond)
			} else if mode == "rest" && off+length == size/2 {
				time.Sleep(23 * time.Second)
			} else if off+length != size {
				time.Sleep(6 * time.Millisecond)
			}
		}
		if n, e := st.Read(reply[:]); n != 0 || e != io.EOF {
			panic("expected end of stream")
		}
		fmt.Print("bursts ", size)
		for _, t := range times {
			fmt.Print(" ", t)
		}
		fmt.Println()
		return
	}
	var received atomic.Int64
	var committed atomic.Int32
	var readClock sync.Mutex
	var lastReply, longest time.Duration
	var wg sync.WaitGroup
	var payloads [flows][]byte
	for j := range payloads {
		payloads[j] = make([]byte, perFlow)
		for i := range payloads[j] {
			payloads[j][i] = sample(j, i)
		}
	}
	start := time.Now()
	count := flows
	if concurrent {
		count = 4
	}
	for j := 0; j < count; j++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			st, e := c.OpenStream("echo.test:7")
			check(e)
			defer st.Close()
			check(st.SetDeadline(time.Now().Add(45 * time.Second)))
			pos, sent := 0, 0
			var buf [16384]byte
			for {
				// Reserve some traffic for each successful cutover.
				limit := perFlow
				if cfg.Paths != 2 && !concurrent {
					limit = limits[committed.Load()]
					if pos == limit && limit < perFlow {
						if ctx.Err() != nil {
							panic(ctx.Err())
						}
						time.Sleep(time.Millisecond)
						continue
					}
				}
				if end := min(pos+(128<<10), limit); sent < end {
					n, e := st.Write(payloads[j][sent:end])
					check(e)
					sent += n
					if sent != end {
						panic("short write")
					}
					if sent == perFlow {
						check(st.(interface{ CloseWrite() error }).CloseWrite())
					}
				}
				n, e := st.Read(buf[:])
				if n > 0 {
					readClock.Lock()
					now := time.Since(start)
					if lastReply != 0 {
						longest = max(longest, now-lastReply)
					}
					lastReply = now
					readClock.Unlock()
				}
				for i, v := range buf[:n] {
					if pos+i >= perFlow || v != ^payloads[j][pos+i] {
						panic(fmt.Sprintf("wrong byte flow %d offset %d", j, pos+i))
					}
				}
				pos += n
				received.Add(int64(n))
				if e == io.EOF {
					break
				}
				check(e)
			}
			if pos != perFlow {
				panic("short read")
			}
		}()
	}
	if concurrent {
		for received.Load() < 64<<10 {
			if ctx.Err() != nil {
				panic(ctx.Err())
			}
			time.Sleep(time.Millisecond)
		}
		st, err := c.OpenStream("echo.test:7")
		check(err)
		defer st.Close()
		check(st.SetDeadline(time.Now().Add(30 * time.Second)))
		times := make([]int64, 0, 16)
		active := 0
		var reply [1024]byte
		for i := 0; i < 16; i++ {
			sent := time.Now()
			n, err := st.Write(payloads[count][1024*i : 1024*(i+1)])
			check(err)
			if n != 1024 {
				panic("short RPC write")
			}
			if i == 15 {
				check(st.(interface{ CloseWrite() error }).CloseWrite())
			}
			_, err = io.ReadFull(st, reply[:])
			check(err)
			times = append(times, time.Since(sent).Microseconds())
			for j, b := range reply {
				if b != ^payloads[count][1024*i+j] {
					panic("wrong RPC reply")
				}
			}
			if received.Load() < int64(count*perFlow) {
				active++
			}
			if i != 15 {
				time.Sleep(6 * time.Millisecond)
			}
		}
		if n, e := st.Read(reply[:]); n != 0 || e != io.EOF {
			panic("expected RPC EOF")
		}
		wg.Wait()
		fmt.Print("rpc ", received.Load()+16384, " ", time.Since(start).Microseconds(), " ", active)
		for _, us := range times {
			fmt.Print(" ", us)
		}
		fmt.Println()
		return
	}
	if cfg.Paths == 2 {
		wg.Wait()
		fmt.Println("lanes", flows, received.Load(), time.Since(start).Microseconds(), longest.Microseconds())
		return
	}
	at := make([]int64, len(milestones))
	for i, n := range milestones {
		for received.Load() < n {
			if ctx.Err() != nil {
				panic(ctx.Err())
			}
			time.Sleep(time.Millisecond)
		}
		at[i] = received.Load()
		check(c.SwitchTo(i + 1))
		if c.ActiveServer() != i+1 || !c.StreamsAvailable() {
			panic("replacement handshake failed")
		}
		committed.Store(int32(i + 1))
	}
	wg.Wait()
	elapsed := time.Since(start).Microseconds()
	fmt.Print("migrated ", flows, " ", received.Load(), " ")
	for _, offset := range at {
		fmt.Print(offset, " ")
	}
	fmt.Println(elapsed, longest.Microseconds())
}
