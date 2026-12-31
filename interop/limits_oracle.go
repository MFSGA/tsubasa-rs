// Loopback initiator for three reverse path policies on the same session.
package main

import (
	"bytes"
	"encoding/binary"
	"fmt"
	"net"
	"os"
	"strconv"
	"time"

	"github.com/AFK-in-RL/tsubasa/crypto"
	"github.com/AFK-in-RL/tsubasa/link"
	"github.com/AFK-in-RL/tsubasa/sizing"
)

func check(err error) {
	if err != nil {
		panic(err)
	}
}
func main() {
	port, err := strconv.ParseUint(os.Args[1], 10, 16)
	check(err)
	var sockets [2]*net.UDPConn
	for i := range sockets {
		sockets[i], err = net.DialUDP("udp4", nil, &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1), Port: int(port)})
		check(err)
		defer sockets[i].Close()
	}
	a, err := crypto.NewInitiator(crypto.DerivePSK(os.Getenv("TSUBASA_PASSWORD")))
	check(err)
	a.Announce(crypto.Cap312 | crypto.CapProbed | crypto.CapBrief)
	hello, err := a.Hello()
	check(err)
	_, err = sockets[0].Write(hello)
	check(err)
	check(sockets[0].SetReadDeadline(time.Now().Add(3 * time.Second)))
	buf := make([]byte, 2048)
	m, err := sockets[0].Read(buf)
	check(err)
	check(sockets[0].SetReadDeadline(time.Time{}))
	session, err := a.Finish(buf[:m])
	check(err)
	l, err := link.New(session, sizing.Window{}, 1452, 0)
	check(err)
	write := func(msg []byte) {
		if len(msg) > 0 {
			_, e := sockets[crypto.Path(msg)].Write(msg)
			check(e)
		}
	}
	incoming := make(chan []byte, 64)
	for _, s := range sockets {
		go func(sock *net.UDPConn) {
			for {
				b := make([]byte, 2048)
				n, e := sock.Read(b)
				if e != nil {
					return
				}
				incoming <- b[:n]
			}
		}(s)
	}
	late := len(os.Args) > 2
	if late {
		l.WantReports(link.ReportEvery)
		l.Carry(1)
	} else {
		l.Carry(2)
		l.OpenPath(1)
		write(l.KeepaliveOn(1))
	}
	const count = 1000
	limits := []int{2, 1, 0}
	total := count * len(limits)
	if late {
		total = 6000
	}
	payload := make([]byte, 1024)
	if late {
		payload = payload[:256]
	}
	var due time.Time
	pending, n := false, 0
	tick := time.NewTicker(time.Millisecond)
	defer tick.Stop()
	timeout := time.After(30 * time.Second)
	for n < total {
		select {
		case <-timeout:
			panic("path limit timeout")
		case <-tick.C:
		case msg := <-incoming:
			events, e := l.Decode(msg)
			check(e)
			for _, ev := range events {
				if ev.Type == link.EventAnswer {
					write(l.TellOn(ev.Path))
				}
				if ev.Type != link.EventData {
					continue
				}
				if !pending || !bytes.Equal(ev.Data, payload[:]) {
					panic("wrong path limit reply")
				}
				pending = false
				n++
			}
		}
		if n == total {
			if late {
				loss, n, interval, samples := l.LossHistory()
				fmt.Printf("history %.6f %.3f %.6f %.3f\n", loss, n, interval, samples)
			}
			return
		}
		if !pending && !time.Now().Before(due) {
			if late {
				if n == 0 {
					l.SayCarry(link.CarryFew | 2)
				}
				if n == count {
					l.OpenPath(1)
					write(l.KeepaliveOn(1))
				}
				if (n < count) == (os.Args[2] == "past") {
					write(l.Keepalive())
				}
			} else if n%count == 0 {
				l.SayCarry(link.CarryFew | limits[n/count])
			}
			for i := range payload {
				payload[i] = byte(n)
			}
			binary.BigEndian.PutUint16(payload[:], uint16(n))
			parts, e := l.Encode(payload[:])
			check(e)
			for _, p := range parts {
				write(p)
			}
			for i := range payload {
				payload[i] = ^payload[i]
			}
			pending = true
			due = time.Now().Add(2 * time.Millisecond)
		}
		for _, p := range l.Tell() {
			write(p)
		}
		for _, p := range l.PathProbes() {
			write(p)
		}
	}
}
