#!/usr/bin/env bash
# Compare report retries with the Go tunnel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/repeat.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/stream/repeat_trace_test.go" <<'GO'
package stream
import (
    "testing"
    "fmt"
    "time"
)
func TestRepeatTrace(t *testing.T) {
    now:=time.Unix(7,0)
    for i:=0;i<128;i++{
        c:=&Conn{lane:&lane{}}
        c.cfg.defaults()
        c.pv.SRTT=time.Duration(1+i*4237)*time.Microsecond
        if i%3==0 {
            c.arr.passed=uint64(1+i*7)
            c.arr.gone=c.arr.passed*uint64(i)/128
        }else if i%5!=0 {
            c.lane.loss.share=float64(i)/128
            c.lane.loss.seen=64
        }
        for j:=0;j<32;j++{
            if (i+j)%13==0 { c.reportWhole(1) }
            if j%9==0 { c.news=true }
            c.ackDue=time.Time{}
            c.reportsSent(now)
            us:=int64(0)
            if !c.ackDue.IsZero() { us=c.ackDue.Sub(now).Microseconds() }
            fmt.Println("report",i,j,c.tellWhole,c.retell,c.repeating,us)
        }
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestRepeatTrace$' -v ./internal/stream) >"$work/all" || { cat "$work/all"; exit 1; }
grep -E '^(report) ' "$work/all" >"$work/go.out"
cargo test --locked --lib streams::schedule::repeat::repeat_trace -- --nocapture | grep -E '^(report) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 4096
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 4,096 repeated ACK decisions and deadlines"
cat >"$work/link/mask_trace_test.go" <<'GO'
package link
import (
    "testing"
    "fmt"
    "time"
)
func TestMaskTrace(t *testing.T) {
    l:=&Link{}
    for i:=0;i<2048;i++{
        l.ctl.every.Store(int64(i%5))
        t:=time.Unix(7,0)
        for id:=range l.paths {
            p:=&pathState{}
            x:=(i*37+id*71)%83
            p.pkts=4
            p.toldPkts=uint64(3+x%2)
            p.dataAt=t.Add(time.Duration(x%7)*time.Millisecond)
            p.toldAt=t.Add(3*time.Millisecond)
            l.paths[id]=p
        }
        l.ctl.owed.Store(uint32((i*123+21)%65536))
        l.ReportNow(uint8(i%16),i%3!=0)
        fmt.Println("mask",i,l.ctl.owed.Load(),l.retold)
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestMaskTrace$' -v ./link) >"$work/all" || { cat "$work/all"; exit 1; }
grep -E '^(mask) ' "$work/all" >"$work/go.out"
cargo test --locked --lib session::stream::mask_trace -- --nocapture | grep -E '^(mask) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 2048
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 2,048 path report masks and repeat histories"
