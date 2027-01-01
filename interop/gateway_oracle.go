// Exercise the pinned relay with an explicit loopback destination.
// The client accepts TCP and a single local UDP source on the same port.
package main

import (
	"context"
	"errors"
	"github.com/AFK-in-RL/tsubasa/crypto"
	"github.com/AFK-in-RL/tsubasa/relay"
	"io"
	"net"
	"os"
	"strconv"
)

func check(err error) {
	if err != nil {
		panic(err)
	}
}

func local(port string) *net.UDPAddr {
	n, err := strconv.ParseUint(port, 10, 16)
	check(err)
	if n == 0 {
		panic("port must be nonzero")
	}
	return &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1), Port: int(n)}
}

func stream(c *relay.Client, conn *net.TCPConn, target string) {
	defer conn.Close()
	st, err := c.OpenStream(target)
	check(err)
	defer st.Close()
	done := make(chan struct{})
	go func() {
		defer close(done)
		io.Copy(st, conn)
		st.(interface{ CloseWrite() error }).CloseWrite()
	}()
	io.Copy(conn, st)
	conn.CloseWrite()
	<-done
}

func datagrams(c *relay.Client, sock *net.UDPConn, target string) {
	var buf [65536]byte
	n, src, err := sock.ReadFromUDPAddrPort(buf[:])
	check(err)
	flow, err := c.OpenUDP(target)
	check(err)
	defer flow.Close()
	go func() {
		for {
			msg, e := flow.ReadDatagram()
			check(e)
			_, e = sock.WriteToUDPAddrPort(msg, src)
			check(e)
		}
	}()
	check(flow.SendDatagram(buf[:n]))
	for {
		n, from, e := sock.ReadFromUDPAddrPort(buf[:])
		check(e)
		if src == from {
			check(flow.SendDatagram(buf[:n]))
		}
	}
}

func main() {
	ctx := context.Background()
	server := os.Args[1] == "server"
	if !server && os.Args[1] != "client" {
		panic("server or client")
	}
	peer, target := local(os.Args[2]), local(os.Args[3]).String()
	password := os.Getenv("TSUBASA_PASSWORD")
	if password == "" {
		panic("missing fixture password")
	}
	cfg := relay.Config{PSK: crypto.DerivePSK(password), MaxWire: 1452, Streams: true}
	bind := peer
	if !server {
		bind = &net.UDPAddr{IP: peer.IP}
	}
	// NewServer uses the socket supplied by its caller. Follow the same
	// single-port buffer setup as the upstream command under burst load.
	sock, err := relay.ListenUDP(bind.String(), false)
	check(err)
	defer sock.Close()
	if server {
		cfg.Dial = func(ctx context.Context, network, addr string) (net.Conn, error) {
			if addr != target || (network != "tcp" && network != "udp") {
				return nil, errors.New("unexpected destination")
			}
			return (&net.Dialer{}).DialContext(ctx, network+"4", target)
		}
		check(relay.NewServer(sock, local("9"), cfg).Run(ctx))
		return
	}
	c := relay.NewClient(sock, peer, cfg, 0)
	check(c.Start(ctx))
	app := local(os.Args[4])
	u, err := net.ListenUDP("udp4", app)
	check(err)
	defer u.Close()
	go datagrams(c, u, target)
	l, err := net.ListenTCP("tcp4", &net.TCPAddr{IP: app.IP, Port: app.Port})
	check(err)
	defer l.Close()
	for {
		conn, err := l.AcceptTCP()
		check(err)
		go stream(c, conn, target)
	}
}
