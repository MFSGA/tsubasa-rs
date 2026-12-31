#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/probes.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/stream/clock_test.go" <<'GO'
package stream
import ("testing"; "fmt"; "time")
func TestCompareProbes(t *testing.T){
 now:=time.Now()
 for i:=0;i<512;i++{
    a,b:=&lane{},&lane{}
    c:=&Conn{lane:a,lanes:[]*lane{a,b}}
    c.cfg.defaults()
    a.pv.SRTT,a.pv.RTTVar=time.Duration(i*6741%64000)*time.Microsecond,time.Duration(i*764%12100)*time.Microsecond
    b.pv.SRTT,b.pv.RTTVar=time.Duration(i*2419%152000)*time.Microsecond,time.Duration(i*456%32000)*time.Microsecond
    b.here=i%4!=3
    if i%4!=2 {b.pv.InFlight=100}
    c.ptoCount=i%11
    fmt.Println("timeout",i,c.pto().Microseconds())
 }
 for _,rate:=range []int{0,1,12,50,99,134,230,348,504,650,772} {
    for cut:=1;cut<=2;cut++{
        for _,critical:=range []bool{false,true}{
            c:=&Conn{lane:&lane{}}
            c.cfg.defaults()
            c.loss.remember(float64(rate)/1000)
            s:=&stripe{must:1,k:1,on:c.lane,size:1024,closed:true,uncut:cut==1}
            if critical{s.size=111}
            c.stripes=[]*stripe{s}
            fmt.Println("count",rate,cut,critical,c.stripeProbe(now).poke)
        }
    }
 }
}
GO
(cd "$work" && go test -count=1 -run '^TestCompareProbes$' -v ./internal/stream) >"$work/all" || { cat "$work/all"; exit 1; }
grep -E '^(timeout|count) ' "$work/all" >"$work/go.out"
cargo test --locked --lib streams::schedule::probes::probe_trace -- --nocapture | grep -E '^(timeout|count) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 556
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 512 multipath probe timers and 44 repair probe budgets"
