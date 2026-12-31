#!/usr/bin/env bash
# Exercise unexported Go decisions in an ephemeral checkout. The source checkout is untouched.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/rtt.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/cc/compare_test.go" <<'GO'
package cc
import ("time";"testing";"fmt")
func TestRustSeeds(t *testing.T){
 for offset:=0;offset<5;offset++ {
    start:=time.UnixMilli(500)
    e:=NewAt(start)
    trip:=40*time.Millisecond
    e.Seed(trip)
    for i:=0;i<=16;i++ {
        e.Sizes([]int{508,948,1273,1452,2048}[(i+offset)%5])
        v:=e.View()
        fmt.Printf("ceiling %d %d %d %d %d %d %.3f %.0f\n",offset,i,v.MSS,v.First,v.Window,v.BDP,v.Pacing,v.Bandwidth)
        now:=start.Add(time.Duration(i)*50*time.Millisecond)
        e.rate.onAck(now,uint64(i+1)*40000,rateSample{rate:1e6,priorDelivered:uint64(i)*40000,
            rtt:trip,sent:now.Add(-trip)},0)
        if i==5 {e.rate.cycleIdx=7}
    }
 }
 for _,delay:=range []int{0,50,500,1000,5000,25000,300000,1500000} {
    start:=time.Now()
    e:=NewAt(start)
    e.Sizes(1452) // same maximum as the default UDP link
    e.Seed(time.Duration(delay)*time.Microsecond)
    v:=e.View()
    fmt.Printf("seed %d %d %d %d %.3f\n",delay,v.SRTT,v.RTTVar,v.MinRTT,v.Pacing)
    now:=start.Add(time.Second)
    for n:=1;n<=128;n++ {
        if n%31==0 { now=now.Add(3*time.Second) }
        now=now.Add(time.Duration(1300+n*5)*time.Microsecond)
        tx:=now.Add(-time.Duration(40000+n*47%10300)*time.Microsecond)
        recv:=tx.Sub(start)+time.Duration((n*331)%12000-5000)*time.Microsecond
        e.OnSend(uint64(n),1200,tx,Offered,false)
        hold:=time.Duration(n*199%32000)*time.Microsecond
        e.OnAck(Ack{Ctr:uint64(n),Number:uint64(n),Packets:uint64(n),Bytes:uint64(n)*1200,RecvAt:recv,Hold:hold},now)
        if n%13==0 {e.Seed(350*time.Millisecond)}
        v=e.View()
        fmt.Printf("measured %d %d %d %d %d %d\n",delay,n,v.SRTT,v.RTTVar,v.Out,v.OutLeast)
    }
 }
}
GO
(cd "$work" && go test -count=1 -run '^TestRustSeeds$' -v ./internal/cc) | grep -E '^(seed|measured|ceiling) ' >"$work/go.out"
cargo test --locked --lib controller::tests::size_trace -- --nocapture | grep '^ceiling ' >"$work/rust.out"
cargo test --locked --lib path::rtt_trace -- --nocapture | grep -E '^(seed|measured) ' >>"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 1117
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 85 controller resize states, 8 handshake estimates and 1,024 RTT, variance and forward-delay updates"
