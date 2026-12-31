#!/usr/bin/env bash
# Compare startup and low-rate loss decisions with the Go tunnel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/line.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive "$(<interop/upstream.rev)" | tar -xf - -C "$work"
cat >"$work/internal/cc/line_trace_test.go" <<'GO'
package cc
import (
    "testing"
    "fmt"
    "time"
)
func TestLineTrace(t *testing.T) {
    for i:=0;i<1024;i++ {
        m:=[]int{1452, 948, 1200, 512}[i%4]
        b:=NewRate(m)
        for j:=0;j<12;j++ {
            q:=0
            if i/128%2!=0 && j>0 {q=4}
            dt:=time.Duration(50+q)*time.Millisecond
            at:=time.UnixMilli(5000+int64(j*60))
            n:=[]int{12,32,72,160}[i/4%4]
            k:=n*[]int{0,3,24,53,74,88,41,9}[i/16%8]/100
            limited:=i/256%2==1 && j>=6 && j<=7
            if b.mode!=bbrStartup && i/512==0 {k/=8}
            rate:=float64(m*1600)
            if i%3==0 {rate=float64(m*480)}
            phase:=b.phase(limited)
            b.fateOf(phase,float64((n-k)*m),float64(k*m))
            before:=b.mode
            b.onAck(at,uint64(j+1)*40000,rateSample{rate:rate,priorDelivered:uint64(j)*40000,
                rtt:dt, out:dt, queue:time.Duration(q)*time.Millisecond,
                sent:at.Add(-dt),appLimited:limited,cruised:phase==phaseCruise},0)
            if before!=bbrProbeBW && b.mode==bbrProbeBW {b.cycleIdx=7}
            fmt.Printf("lossline %d %d %s %.3f %.8f %d %.0f %.0f %.3f\n",i,j,b.mode,b.pacingGain,b.lossFactor(),b.cwnd(),b.bw.get(),b.knee,b.lasts())
        }
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestLineTrace$' -v ./internal/cc) >"$work/all" || { cat "$work/all"; exit 1; }
grep -E '^(lossline) ' "$work/all" >"$work/go.out"
cargo test --locked --lib controller::line::loss_line_trace -- --nocapture | grep -E '^(lossline) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 12288
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 12,288 startup loss and drain decisions"
