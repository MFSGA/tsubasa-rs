#!/usr/bin/env bash
# Inject a synthetic clock into both rate controllers, independent of the kernel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
work=$(mktemp -d "$PWD/target/rate.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
export GOMODCACHE="$PWD/target/go-mod"
cat > "$work/internal/cc/trace_test.go" <<'GO'
package cc
import ("fmt";"testing";"time")
func TestCompareFeedback(t *testing.T){
    for c:=0;c<8;c++{
        start:=time.Unix(1,0)
        e:=NewAt(start)
        e.Sizes(1452)
        type report struct{due int; a Ack}
        var acks []report
        arrival:=0
        var delivered,packets uint64
        prev:=bbrStartup
        for i:=1;i<=1024;i++{
            us:=500*i
            now:=start.Add(time.Duration(us)*time.Microsecond)
            waiting:=512*1024
            if c==3 && i%100<40 {waiting=100}
            e.Offer(waiting,now)
            size,kind:=1200,Offered
            if c==2 && i%5==0 {size,kind=93,Filler}
            e.OnSend(uint64(i),size,now,kind,false)
            cost:=400
            switch c {
            case 1:cost=590
            case 4:cost=740;if i>=256{cost=410}
            case 6:cost=610;if i%180>=100{cost=300}
            case 7:cost=355;if i>=200{cost=515}
            }
            if kind==Filler {cost=31}
            if c!=5 || i%59!=1{
                arrival=max(arrival,us)+cost
                delivered+=uint64(size)
                packets++
                back:=0
                if c==7 {back=2000+i%24*20}
                acks=append(acks,report{arrival+8000+back,Ack{Ctr:uint64(i),Number:uint64(i),Packets:packets,Bytes:delivered,RecvAt:time.Duration(arrival+4000)*time.Microsecond}})
            }
            for len(acks)>0 && acks[0].due<=us {
                r:=acks[0];acks=acks[1:]
                e.OnAck(r.a,start.Add(time.Duration(r.due)*time.Microsecond))
                v:=e.View()
                if e.rate.mode==bbrProbeBW && prev!=bbrProbeBW {e.rate.cycleIdx=7}
                prev=e.rate.mode
                fmt.Printf("ack %d %d %s %d %d %.0f %.0f %d %d %t\n",c,r.a.Number,v.Mode,v.Round,v.Window,v.Bandwidth,v.Pacing,v.BDP,v.InFlight,v.LimitedUntil!=0)
            }
        }
    }
}
GO
(cd "$work"; go test -count=1 -v ./internal/cc -run '^TestCompareFeedback$') > "$work/go.log" || { cat "$work/go.log";exit 1; }
grep '^ack ' "$work/go.log" >"$work/go.out"
cargo test --locked --lib pacing::feedback::feedback_trace -- --nocapture | grep '^ack ' >"$work/rust.out"
diff -u "$work/go.out" "$work/rust.out"
test "$(wc -l < "$work/go.out")" -eq 7835
echo 'Matched 7,835 feedback samples across eight packet traces'
