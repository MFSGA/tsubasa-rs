// Local peer used to exercise the upstream size declaration on a real session.
package main

import (
	"bytes"
	"github.com/AFK-in-RL/tsubasa/crypto"
	"github.com/AFK-in-RL/tsubasa/link"
	"github.com/AFK-in-RL/tsubasa/sizing"
	"net"
	"os"
	"strconv"
	"time"
)

func check(err error) {
	if err != nil {
		panic(err)
	}
}
func main() {
	port, err := strconv.ParseUint(os.Args[1], 10, 16)
	check(err)
	delay, err := strconv.ParseUint(os.Args[2], 10, 16)
	check(err)
	conn, err := net.DialUDP("udp4", nil, &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1), Port: int(port)})
	check(err)
	defer conn.Close()
	write := func(p []byte) { _, err := conn.Write(p); check(err) }
	buf := make([]byte, 2048)
	a, err := crypto.NewInitiator(crypto.DerivePSK(os.Getenv("TSUBASA_PASSWORD")))
	check(err)
	a.Announce(crypto.Cap312 | crypto.CapProbed | crypto.CapBrief)
	hello, err := a.Hello()
	check(err)
	write(hello)
	check(conn.SetReadDeadline(time.Now().Add(3 * time.Second)))
	n, err := conn.Read(buf)
	check(err)
	session, err := a.Finish(buf[:n])
	check(err)
	l, err := link.New(session, sizing.Window{}, 1452, 0)
	check(err)
	l.AskShape(sizing.Window{}, 948)
	start := time.Now()
	next := start.Add(time.Duration(delay) * time.Millisecond)
	received := 0
	for time.Since(start) < 4*time.Second {
		for _, p := range l.Tell() {
			write(p)
		}
		if !next.IsZero() && !time.Now().Before(next) {
			parts, err := l.Encode(bytes.Repeat([]byte{byte(received)}, 128))
			check(err)
			for _, p := range parts {
				write(p)
			}
			next = time.Time{}
		}
		check(conn.SetReadDeadline(time.Now().Add(time.Millisecond)))
		n, err := conn.Read(buf)
		if e, ok := err.(net.Error); ok && e.Timeout() {
			continue
		}
		check(err)
		events, err := l.Decode(buf[:n])
		check(err)
		for _, ev := range events {
			if ev.Type != link.EventData {
				continue
			}
			if !next.IsZero() || !bytes.Equal(ev.Data, bytes.Repeat([]byte{byte(255 - received)}, 4132)) {
				panic("wrong reply")
			}
			received++
			if received == 12 {
				return
			}
			next = time.Now()
		}
	}
	panic("size declaration timeout")
}
