#!/usr/bin/env bash
# Compare probe pause, growth and completion clocks with the Go tunnel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/probeclock.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/cc/probeclock_trace_test.go" <<'GO'
package cc
import (
    "testing"
    "fmt"
    "time"
)
func TestProbeclockTrace(t *testing.T) {
    for i:=0; i<256; i++ {
        start:=time.UnixMilli(3000)
        b:=NewRate(1452)
        e:=&Estimator{rate:b}
        b.minRTT,b.minAt,b.own,b.filled=40*time.Millisecond,start,40*time.Millisecond,true
        b.bw.update(0,1e6)
        b.enterProbeBW(start)
        b.cycleIdx=3
        if i&1!=0 {b.Gap(3*time.Millisecond)}
        var at=start
        for j:=0;j<96;j++ {
            at=at.Add(time.Duration([]int{8,19,40,56}[i/64])*time.Millisecond)
            if j==0 || j==55 {
                if i&2!=0 { e.Reach(at) } else { e.Seek(at) }
            }
            if j==34 {e.Seek(at)}
            if j==3 && i&4!=0 || j==61 && i&8!=0 {e.Still(at.Add(95*time.Millisecond))}
            limited:=i&16!=0 && (j%21==4 || j%21==8)
            q:=time.Duration(0)
            if i&32!=0 && j>0 { q=time.Duration(j%7)*time.Millisecond }
            dt:=40*time.Millisecond+q
            rate:=float64(1e6)
            if j>2 && j<19 && i%3!=0 {rate*=1.6}
            if j>10 && j<19 && i%5==0 {rate*=2.4}
            phase:=b.phase(limited)
            b.cycleID(limited)
            flight:=0
            if j%13<10 {flight=200000}
            b.onAck(at,uint64(j+1)*40000,rateSample{rate:rate,priorDelivered:uint64(j)*40000,
                rtt:dt, out:dt, queue:q, sent:at.Add(-dt),appLimited:limited,cruised:phase==phaseCruise},flight)
            sought:=int64(0)
            if !b.sought.IsZero() {sought=b.sought.Sub(start).Milliseconds()}
            fmt.Printf("probeclock %d %d %d %.3f %.0f %d %d %d\n",i,j,b.cycleIdx,b.pacingGain,b.pacingRate(dt),b.cycles,b.cwnd(),sought)
        }
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestProbeclockTrace$' -v ./internal/cc) >"$work/all" || { cat "$work/all"; exit 1; }
grep -E '^(probeclock) ' "$work/all" >"$work/go.out"
cargo test --locked --lib controller::probe::probe_clock_trace -- --nocapture | grep -E '^(probeclock) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 24576
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 24,576 bandwidth probe phases, gains, rates, windows and completion clocks"
