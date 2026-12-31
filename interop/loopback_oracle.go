package main
import (
 "bytes"
 "fmt"
 "net"
 "os"
 "strconv"
 "time"
 "github.com/AFK-in-RL/tsubasa/crypto"
 "github.com/AFK-in-RL/tsubasa/internal/frame"
)
func main() {
 if len(os.Args)!=2 {panic("one local port required")}
 p,e:=strconv.Atoi(os.Args[1]);if e!=nil||p<1||p>65535{panic("invalid port")}
 remote:=&net.UDPAddr{IP:net.IPv4(127,0,0,1),Port:p}
 conn,e:=net.DialUDP("udp4",nil,remote);if e!=nil{panic(e)}
 defer conn.Close()
 if e=conn.SetDeadline(time.Now().Add(10*time.Second));e!=nil{panic(e)}
 i,e:=crypto.NewInitiator(crypto.DerivePSK("offline-cross-test-only"));if e!=nil{panic(e)}
 i.Offer(2,2);i.Announce(0)
 hello,e:=i.Hello();if e!=nil{panic(e)}
 if _,e=conn.Write(hello);e!=nil{panic(e)}
 buf:=make([]byte,4096)
 n,e:=conn.Read(buf);if e!=nil{panic(e)}
 session,e:=i.Finish(buf[:n]);if e!=nil{panic(e)}
 message:=[]byte("synthetic-local-echo")
 pl,e:=frame.BuildData(message,7,7+len(message));if e!=nil{panic(e)}
 if _,e=conn.Write(session.Seal(pl));e!=nil{panic(e)}
 n,e=conn.Read(buf);if e!=nil{panic(e)}
 result,e:=session.Open(buf[:n]);if e!=nil{panic(e)}
 body,_,_,e:=frame.Split(result);if e!=nil{panic(e)}
 f,e:=frame.Parse(body);if e!=nil{panic(e)}
 if !bytes.Equal(f.Data,message)||f.Seq!=7{panic("echo mismatch")}
 fmt.Println("OFFICIAL_GO_CLIENT_CORE_LOOPBACK_ECHO_OK")
}
