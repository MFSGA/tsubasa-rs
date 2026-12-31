#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/lanes.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive "$(<interop/upstream.rev)" | tar -xf - -C "$work"
cat >"$work/internal/stream/lanes_trace_test.go" <<'GO'
package stream
import ("fmt";"time";"testing")
func TestLanePlans(t *testing.T){
 now:=time.Now()
 for i:=0;i<192;i++ {
    l:=&lane{}
    v:=&l.pv
    v.MSS=[]int{1452,508,948,1273,2048}[i%5]
    v.First,v.Window=32*v.MSS,100000
    if i%2==0 {v.Window=20000}
    v.SRTT=time.Duration([]int{0,10,100,270}[(i/2)%4])*time.Millisecond
    v.RTTVar=2*time.Millisecond
    v.Bandwidth,v.Pacing=[]float64{0,1.5e6,14e6}[i%3],2e6
    v.Filled=i%5==0
    v.OutLeast=time.Duration(i%8-3)*time.Millisecond
    v.Out=v.OutLeast+time.Duration(i%4)*time.Millisecond
    v.OwnLoss=float64(i%5)*0.05
    if i%7!=0 {v.InFlight=22000;v.Since=now.Add(-time.Duration(i%23)*4*time.Millisecond)}
    l.nextSend=now.Add(time.Duration(i%3)*time.Millisecond)
    v.Heard=now.Add(-time.Duration(i%21)*time.Millisecond)
    fmt.Printf("lane %d %.0f %d %d %d %d\n",i,l.rate(),l.takes(1200),l.bring(1200,1,now),l.surely(1200,1,now),l.done(2<<20))
 }
 c:=&Conn{lane:&lane{}}
 for i:=0;i<64;i++ {
    c.pv.SRTT=time.Duration(i*i*76543)
    c.pv.OutLeast=time.Duration(i-32)*10*time.Millisecond
    for delta:=-1;delta<=1;delta++ {
        c.pv.Out=c.pv.OutLeast+c.pv.SRTT/4+time.Duration(delta)
        c.pv.Queue=time.Second
        if delta>0 {c.pv.Queue=0}
        fmt.Println("reports",i,delta,c.reportsQueue())
    }
 }
 for i:=0;i<48;i++ {
    var tr trial
    for j:=0;j<8;j++ {
        delta:=float64((i+3)*(j+5)*7%27+i%5)-15
        tr.n++;tr.sum+=delta;tr.sq+=delta*delta
        fmt.Println("trial",i,j,tr.says())
    }
    a,b:=&lane{},&lane{alike:true,helps:true}
    a.pv.Stood=10*time.Millisecond
    b.pv.Stood,b.pv.MinRTT,b.pv.Keep=time.Duration(i)*500*time.Microsecond,25*time.Millisecond,time.Millisecond
    c:=&Conn{main:a}
    fmt.Printf("yield %d %.8f\n",i,c.yields(b))
 }
 var a arrivals
 for i:=0;i<9000;i++ {
    pn:=uint64(1+(i/8)*8+[]int{0,2,4,6,1,3,5,7}[i%8])
    if pn%97==0 {continue}
    at:=now.Add(time.Duration(i)*100*time.Microsecond)
    a.add(pn,at,true)
    a.addBy(uint8(pn%2),pn,at,pn%83==0)
    a.settle(at,4*time.Millisecond)
    out:=putUv([]byte{fAgain},uint64(a.lostAgain()*1000+.5))
    fmt.Printf("arrival %d %d %d %d %d %x\n",i,a.settled,a.open,a.lateness(),a.wait,a.appendWays(out))
 }
}
GO
(cd "$work" && go test -count=1 -run '^TestLanePlans$' -v ./internal/stream) | grep -E '^(lane|reports|trial|yield|arrival) ' >"$work/go.out"
for name in lane::lane_trace lane::report_queue_trace lane::search::helper_trace arrival::tests::arrival_trace; do
    cargo test --locked --lib "streams::$name" -- --nocapture | grep -E '^(lane|reports|trial|yield|arrival) ' >>"$work/rust.out"
done
test "$(wc -l <"$work/go.out")" -eq 9724
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 192 arrival estimates, 192 ACK queue decisions, 384 helper decisions, 48 sharing ratios and 8,908 reorder updates"

cat >"$work/internal/cc/stream_flight_test.go" <<'GO'
package cc
import ("fmt";"time";"testing")
func TestStreamFlight(t *testing.T) {
 start:=time.Now()
 e:=NewAt(start)
 sizes:=[]uint64{0}
 for i:=1;i<=512;i++ {
    at:=start.Add(time.Duration(i)*100*time.Microsecond)
    n,kind:=1000+i%390,Offered
    if i%5<2 {n,kind=72,Filler}
    e.OnSend(uint64(i),n,at,kind,kind==Offered)
    sizes=append(sizes,sizes[i-1]+uint64(n))
    if i>=16 && i%4==0 {
        id:=uint64(i-9)
        e.OnAck(Ack{Ctr:id,Number:id,Packets:id,Bytes:sizes[id],RecvAt:time.Duration(id*100+500)*time.Microsecond},at)
    }
    v:=e.View()
    var since int64
    if !v.Since.IsZero() {since=v.Since.Sub(start).Microseconds()}
    fmt.Println("flight",i,v.InFlight,since)
 }
}
GO
(cd "$work" && go test -count=1 -run '^TestStreamFlight$' -v ./internal/cc) | grep '^flight ' >"$work/go.out"
cargo test --locked --lib path::stream_flight_trace -- --nocapture | grep '^flight ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 512
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 512 outstanding byte counts and earliest send times including control traffic"
