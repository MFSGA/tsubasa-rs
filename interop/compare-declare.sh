#!/usr/bin/env bash
# Compare versioned declarations, retry intervals and confirmation timing with the Go tunnel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/declare.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/link/declare_trace_test.go" <<'GO'
package link
import (
    "testing"
    "fmt"
    "time"
    "github.com/AFK-in-RL/tsubasa/crypto"
    "github.com/AFK-in-RL/tsubasa/sizing"
)
func TestDeclareTrace(t *testing.T) {
    zero := time.Now()
    for c:=0;c<192;c++ {
        tags:=[]byte{17,23}
        if c>=64 {tags=[]byte{17,22,23}}
        if c>=128 {tags=[]byte{17,18,22,23}}
        l,err:=New(&crypto.Session{},sizing.Window{},1452,0)
        if err!=nil{t.Fatal(err)}
        l.hsRTT.Store(int64(c*7%140)*int64(time.Millisecond))
        at:=zero
        for step:=0;step<40;step++ {
            at=at.Add(time.Duration((c*13+step*31)%65)*time.Millisecond)
            if step==0 || step==13 || step==25 {
                l.ctl.declare(17,[]byte{1,137,2,24,3,180+byte(step/25)},at.Add(rideFor))
            }
            if c>=128 && (step==0 || step==6 || step==23) {
                l.ctl.declare(18,[]byte{0x40+byte((c+step)%17)},at.Add(rideFor))
            }
            if c>=64 && (step==0 || step==5 || step==18) {
                v:=make([]byte,30)
                for i:=range v {v[i]=byte(step)}
                l.ctl.declare(22,v,at.Add(rideFor))
            }
            if step==0 || step==9 || step==21 || step==34 {
                l.ctl.declare(23,[]byte{0,0,78,32+byte(step)},at.Add(rideFor))
            }
            if step%4==2 {
                tag:=tags[(step/4+c)%len(tags)]
                ver:=l.ctl.mine[tag-16].ver
                if (c+step)%5==0{ver--}
                l.told([]byte{2,3,tag,byte(ver>>8),byte(ver)},0,at,false)
            }
            room:=[]int{0,7,8,9,10,11,17,18,19,48}[(c*7+step*3)%10]
            if c>=64 {room=[]int{0,8,10,33,34,35,42,44,51,52}[(c*7+step*3)%10]}
            out:=l.gather(0,at,room,step%3==1)
            line:=fmt.Sprintf("declare %d %d %d [",c,step,l.ctl.round.Load()/1000)
            for i,v:=range out {
                if i>0 {line+=", "}
                line+=fmt.Sprintf("%02x", v)
            }
            line+="]"
            for _,tag:=range tags{
                d:=l.ctl.mine[tag-16]
                when:=int64(-1)
                if !d.seen {when=d.again.Sub(zero).Microseconds()}
                line+=fmt.Sprintf(" %d %d %d",d.ver,d.tries,when)
            }
            fmt.Println(line)
        }
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestDeclareTrace$' -v ./link) >"$work/all" || { cat "$work/all"; exit 1; }
grep -E '^(declare) ' "$work/all" >"$work/go.out"
cargo test --locked --lib session::declaration::declaration_trace -- --nocapture | grep -E '^(declare) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 7680
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 7,680 batches of fields, confirmation times, versions and retry clocks"
