// Stream UDP load generator for the Linux loopback comparison.
package main

import (
	"bufio"
	"bytes"
	"context"
	"encoding/binary"
	"fmt"
	"net"
	"os"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/AFK-in-RL/tsubasa/crypto"
	"github.com/AFK-in-RL/tsubasa/relay"
)

func check(e error) {
	if e != nil {
		panic(e)
	}
}

func arg(i int) int {
	value, err := strconv.Atoi(os.Args[i])
	check(err)
	return value
}

func command(reader *bufio.Reader, expected string) {
	line, err := reader.ReadString('\n')
	check(err)
	if line != expected+"\n" {
		panic("expected " + expected)
	}
}

func local(p int) *net.UDPAddr { return &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1), Port: p} }

// Issue complete 16-message bursts. Replies may arrive in any order within
// a burst, but each sequence must occur once with all its original bytes inverted.
func bursts(flow relay.DatagramFlow, sizes []int, payload, expected []byte, samples []int64) {
	sender, ok := flow.(interface{ SendDatagrams([][]byte) error })
	if !ok {
		panic("missing Streams batch support")
	}
	var packets [16][]byte
	for j := range packets {
		packets[j] = bytes.Clone(payload[:sizes[j%len(sizes)]])
	}
	for base := 0; base < len(samples); base += len(packets) {
		for j, p := range packets {
			binary.BigEndian.PutUint32(p[4:], uint32(base+j+1))
		}
		var seen [16]bool
		started := time.Now()
		check(sender.SendDatagrams(packets[:]))
		for range packets {
			data, err := flow.ReadDatagram()
			ns := time.Since(started).Nanoseconds()
			check(err)
			if len(data) < 8 {
				panic("truncated burst reply")
			}
			seq := ^binary.BigEndian.Uint32(data[4:8])
			j := int(seq) - base - 1
			if j < 0 || j >= len(packets) || seen[j] {
				panic("unexpected burst sequence")
			}
			seen[j] = true
			binary.BigEndian.PutUint32(expected[4:], ^seq)
			if !bytes.Equal(data, expected[:len(packets[j])]) {
				panic("wrong burst echo")
			}
			samples[base+j] = ns
		}
	}
}

func main() {
	batch := len(os.Args) == 10 && os.Args[9] == "burst"
	if len(os.Args) != 9 && !batch {
		panic("expected port, target, sessions, flows, count, bytes, interval_us and open_burst")
	}
	peer, dest, sessions, total, count := local(arg(1)), local(arg(2)).String(), arg(3), arg(4), arg(5)
	wave := arg(8)
	if wave < 1 || wave > 512 || sessions < 1 || sessions > 128 || total < 1 || total > 1024 || total%sessions != 0 ||
		count < 1 || count > 524288/total || arg(7) < 0 || arg(7) > 1000000 ||
		peer.Port < 1 || peer.Port > 65535 || arg(2) < 1 || arg(2) > 65535 {
		panic("bad parameters")
	}
	var sizes []int
	capacity := 0
	for _, part := range strings.Split(os.Args[6], ",") {
		n, err := strconv.Atoi(part)
		check(err)
		if n < 8 || n > 1200 {
			panic("bad payload size")
		}
		sizes = append(sizes, n)
		capacity = max(capacity, n)
	}
	if batch && (arg(7) != 0 || count%16 != 0 || 16%len(sizes) != 0) {
		panic("expected complete, unpaced bursts")
	}
	if len(sizes) > 4 || count%len(sizes) != 0 {
		panic("incomplete size cycle")
	}
	password := os.Getenv("TSUBASA_PASSWORD")
	if password == "" {
		panic("no password")
	}
	cfg := relay.Config{PSK: crypto.DerivePSK(password), MaxWire: 1452, Streams: true}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	clients := make([]*relay.Client, sessions)
	for i := range clients {
		sock, e := relay.ListenUDP(local(0).String(), false)
		check(e)
		defer sock.Close()
		clients[i] = relay.NewClient(sock, peer, cfg, 0)
		check(clients[i].Start(ctx))
	}
	var ready, done sync.WaitGroup
	done.Add(total)
	start := make(chan struct{})
	samples := make([]int64, total*count)
	elapsed := make([]int64, total)
	var begin time.Time
	step := time.Duration(arg(7)) * time.Microsecond
	ticks := make([]chan time.Time, total)
	for id := range total {
		ready.Add(1)
		if step > 0 {
			ticks[id] = make(chan time.Time, count)
		}
		f, e := clients[id%sessions].OpenUDP(dest)
		check(e)
		go func() {
			payload := bytes.Repeat([]byte{byte(id)}, capacity)
			offset := id ^ (id / sessions)
			binary.BigEndian.PutUint32(payload, uint32(id))
			expected := make([]byte, capacity)
			for i, c := range payload {
				expected[i] = ^c
			}
			for i := 0; i <= count; i++ {
				if i == 1 {
					ready.Done()
					<-start
					if batch {
						bursts(f, sizes, payload, expected, samples[id*count:(id+1)*count])
						break
					}
				}
				binary.BigEndian.PutUint32(payload[4:], uint32(i))
				binary.BigEndian.PutUint32(expected[4:], ^uint32(i))
				n := sizes[(offset+i)%len(sizes)]
				now := time.Now()
				if i > 0 && step > 0 {
					now = <-ticks[id]
				}
				check(f.SendDatagram(payload[:n]))
				data, e := f.ReadDatagram()
				check(e)
				ns := time.Since(now).Nanoseconds()
				if !bytes.Equal(data, expected[:n]) {
					panic(fmt.Sprintf("wrong echo %d at %d", id, i))
				}
				if i != 0 {
					samples[id*count+i-1] = ns
				}
			}
			elapsed[id] = time.Since(begin).Nanoseconds()
			done.Done()
		}()
		if (id+1)%wave == 0 {
			ready.Wait()
		}
	}
	reader := bufio.NewReader(os.Stdin)
	ready.Wait()
	fmt.Println("READY")
	command(reader, "RUN")
	begin = time.Now()
	close(start)
	// The scheduled instant includes wakeup and queueing delays.
	for i := 0; step > 0 && i < count; i++ {
		deadline := begin.Add(step * time.Duration(i))
		time.Sleep(time.Until(deadline))
		for _, tick := range ticks {
			tick <- deadline
		}
	}
	done.Wait()
	fmt.Println("DONE")
	command(reader, "REPORT")
	sort.Slice(samples, func(i, j int) bool { return samples[i] < samples[j] })
	sort.Slice(elapsed, func(i, j int) bool { return elapsed[i] < elapsed[j] })
	pct := func(p int) int64 { return samples[(len(samples)*p+999)/1000-1] }
	tail := samples[len(samples)-(len(samples)+99)/100:]
	var sum int64
	for _, t := range tail {
		sum += t
	}
	fmt.Println(len(samples), elapsed[total-1], pct(500), pct(950), pct(990), pct(999), pct(1000), sum/int64(len(tail)))
	command(reader, "END")
	// The application sockets belong to the driver. Stop the relay
	// readers before deferred closes can wake them on a dead socket.
	cancel()
	for _, client := range clients {
		client.Wait()
	}
}
