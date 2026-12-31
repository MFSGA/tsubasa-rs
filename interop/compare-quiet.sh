#!/usr/bin/env bash
# Exercise unexported Go decisions in an ephemeral checkout. The source checkout is untouched.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/quiet.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/stream/compare_test.go" <<'GO'
package stream
import ("testing";"fmt";"time")
func TestCompareQuiet(t *testing.T) {
    for i:=0;i<1024;i++{
        l:=&lane{limited:i%5==2}
        mp:=560+i*107%853
        c:=&Conn{lane:l,cfg:Config{Overhead:40, MaxPacket:func()int{return mp},TailRepair:true}}
        l.pv.MSS=1452
        l.loss.remember(float64(i*7%211)/1000)
        k:=1+i*11%64
        passed:=i*13%(k+1)
        closed:=&stripe{on:l,k:k,got:passed-min(i%3,passed),repGot:i%5,repFly:i%7,fly:k-passed,uncut:i%3==1,closed:true,size:k*300,first:1}
        more:=1+i*13%17
        open:=&stripe{on:l,k:more,fly:more,sooner:i%11<3,size:more*200,first:uint64(k+1)}
        c.stripes=[]*stripe{closed,open}
        for _,s:=range c.stripes {
            for j:=0;j<s.k;j++ {
                s.members=append(s.members,&sentPacket{pn:s.first+uint64(j),on:l,b:make([]byte,200)})
            }
        }
        l.open=open
        at:=time.Unix(1,0)
        c.quiet(at,i%4!=0)
        if i%4==1 {c.quiet(at.Add(time.Microsecond),false)}
        delay:=l.quietDue.Sub(at)
        c.quietLane(l.quietDue)
        fmt.Print("quiet ",i," ",delay.Nanoseconds())
        for j:=0;j<2;j++ {
            for _,s:=range c.stripes {
                n:=0
                if s.aim>0 {for c.stripeGrants(s,0,s.repFly+n){n++}}
                fmt.Print(" ",s.tail," ",n)
                s.repFly+=n
                s.aim,s.ahead=0,false
            }
            c.certainty()
        }
        fmt.Println()
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestCompareQuiet$' -v ./internal/stream) >"$work/all" || { cat "$work/all"; exit 1; }
grep '^quiet ' "$work/all" >"$work/go.out"
cargo test --locked --lib streams::stripe::quiet::tests::quiet_trace -- --nocapture | grep '^quiet ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 1024
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 1,024 quiet timers and 4,096 tail repair budgets"
