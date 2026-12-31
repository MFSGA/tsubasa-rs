#!/usr/bin/env bash
# Compare burst classification below capacity with the Go tunnel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/timing.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/cc/timing_trace_test.go" <<'GO'
package cc
import (
    "testing"
    "fmt"
    "time"
)
func TestTimingTrace(t *testing.T) {
    for i:=0;i<512;i++ {
        now:=time.Unix(100,0)
        e:=NewAt(now)
        e.Sizes(1452)
        b:=e.rate
        m:=i%8
        e.told=true
        e.srtt=time.Duration([]int{12,40,120,600}[i/8%4])*time.Millisecond
        b.filled=m>0
        b.bw.update(0,[]float64{375000,1e6,1.25e6,3133333}[i/32%4])
        switch m {
        case 1: b.mode,b.pacingGain=bbrDrain,1/bbrHighGain
        case 2: b.mode,b.pacingGain,b.drained=bbrDrain,0.75,true
        case 3: b.mode,b.pacingGain=bbrProbeRTT,1
        case 4,5,6,7:
            b.mode,b.cycleIdx,b.pacingGain=bbrProbeBW,m-4,[]float64{1.25,0.75,1,1}[m-4]
            b.beginCycle(true)
        }
        for j:=0;j<32;j++ {
            n:=[]int{1200,1200,67,983,1452,1200,396,404}[j%8]
            step:=[]int{3,127,2100,3100,460,0,1700,9600}[(j+i/128)%8]
            now=now.Add(time.Duration(step)*time.Microsecond)
            kind:=Offered
            if j==3 || j==20 || j==28 {kind=Filler}
            if j==13 || j==24 {e.ackSum=e.sum}
            if j==16 && i&128!=0 {b.still=now.Add(7*time.Millisecond)}
            if j/8%2==i/256 {e.limitedUntil=e.sum+1} else {e.limitedUntil=0}
            e.OnSend(uint64(j+1),n,now,kind,false)
            t:=e.tag
            fmt.Println("timing",i,j,t.phase,t.limited,t.pushed,t.cycle!=0,b.cyc[b.cycles%4].full,int(b.pacingRate(e.srtt)))
        }
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestTimingTrace$' -v ./internal/cc) >"$work/all" || { cat "$work/all"; exit 1; }
grep -E '^(timing) ' "$work/all" >"$work/go.out"
cargo test --locked --lib pacing::timing::send_trace -- --nocapture | grep -E '^(timing) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 16384
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 16,384 send classifications, cycle eligibility and pacing rates"
