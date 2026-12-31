#!/usr/bin/env bash
# Exercise unexported Go decisions in an ephemeral checkout. The source checkout is untouched.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/brief.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/stream/compare_test.go" <<'GO'
package stream
import ("testing";"fmt";"time")
func TestCompareBrief(t *testing.T) {
 // Observe the actual send path, including how "must" differs from
 // the return of member() for pure datagrams on Cap312.
 for _,size:=range []int{75,512,1300} {
    conn:=newConn(Config{Client:true,Send:func(uint8,[]byte,bool)error{return nil},Reads312:func()bool{return true},MaxPacket:func()int{return 1400}})
    st,err:=conn.Open("udp:echo.test:7")
    if err!=nil {t.Fatal(err)}
    conn.fillStream(st,nil,1400,nil)
    if err:=st.SendDatagram(make([]byte,size));err!=nil {t.Fatal(err)}
    now:=time.Now()
    sendNext(conn,now,1400)
    if len(conn.stripes)!=1 {t.Fatalf("stripes %d",len(conn.stripes))}
    s:=conn.stripes[0]
    conn.briefTimer(now.Add(9*time.Millisecond))
    until:=conn.stripeProbe(now.Add(10*time.Millisecond))
    conn.briefTimer(now.Add(1100*time.Millisecond))
    fmt.Println("lifetime",size,s.brief,s.cut(),until==s,conn.stripeProbe(now.Add(1101*time.Millisecond))==s)
 }
 l:=&lane{}
 c:=&Conn{lane:l}
 now:=time.Unix(1,0)
 s:=&stripe{began:now}
 for i:=0;i<256;i++ {
    dt:=i*239%1203
    if i%67==0 {dt=9300}
    now=now.Add(time.Duration(dt)*time.Microsecond)
    until:=c.briefEnd(s,now)
    fmt.Println("quiet",i,until.Sub(now).Nanoseconds())
    if !until.After(now) {s.began=now}
 }
 for _,k:=range []int{1,4,23,64,256} {
   for _,cut:=range []int{1,2} {
     for _,v:=range [][3]int{{0,0,0},{0,15,0},{12,34,64},{82,0,300},{70,550,985},{410,23,212}} {
       for i:=0;i<4;i++ {
          l.loss=lossShare{}
          l.loss.remember(float64(v[0])/1000)
          l.spells=spells{n:1000,lost:float64(v[1])}
          c.lostAgain=float64(v[2])/1000
          s:=&stripe{k:k,members:make([]*sentPacket,k),on:l,brief:true,uncut:cut==1,fly:k,size:1024,aim:bulk,ahead:true}
          if i%2==0 {s.aim=certain;s.tail=true}
          if i>=2 {s.fly--}
          n:=0
          for c.stripeGrants(s,0,n) {n++}
          fmt.Println("grant",k,cut,v[0],v[1],v[2],i,n)
       }
     }
   }
 }
}
GO
(cd "$work" && go test -count=1 -run '^TestCompareBrief$' -v ./internal/stream) >"$work/all" || { cat "$work/all"; exit 1; }
grep -E '^(quiet|grant|lifetime) ' "$work/all" >"$work/go.out"
cargo test --locked --lib streams::stripe::brief::tests::brief_trace -- --nocapture | grep -E '^(quiet|grant|lifetime) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 499
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 3 datagram lifetimes, 256 deadlines and 240 conditional repair budgets"
