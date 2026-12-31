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
import ("fmt"; "testing"; "time")
func TestWireTrace(t *testing.T) {
    c := NewRate(1452)
    for i:=0; i<17; i++ {
        rtt, ms := 40, i*50
        if i>=14 { rtt,ms = 45,12000+(i-14)*1000 }
        if i==16 { rtt=43 }
        now := time.UnixMilli(int64(ms))
        d := time.Duration(rtt)*time.Millisecond
        c.onAck(now,uint64(i+1)*40000,rateSample{rate:1e6,priorDelivered:uint64(i)*40000,
            rtt:d, sent:now.Add(-d)},0)
        fmt.Printf("sample %d %s %.3f %d\n",i,c.mode,c.pacingGain,c.cwnd())
        if i==5 { c.cycleIdx=7 } // align the randomized cruise offset
    }
}
GO
(cd "$work"; go test -count=1 -v ./internal/cc -run '^TestWireTrace$') | grep '^sample ' >"$work/go.trace"
cargo test --locked --lib controller::tests::full_cycle -- --nocapture | grep '^sample ' >"$work/rust.trace"
test "$(wc -l <"$work/go.trace")" -eq 17
diff -u "$work/go.trace" "$work/rust.trace"
cat "$work/rust.trace"
