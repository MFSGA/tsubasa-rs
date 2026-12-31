#!/usr/bin/env bash
# Compare quiet Streams ping scheduling with the Go tunnel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/lull.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/stream/lull_trace_test.go" <<'GO'
package stream
import (
    "testing"
    "fmt"
    "time"
)
func TestLullTrace(t *testing.T) {
    for n:=0;n<128;n++ {
        c:=&Conn{lane:&lane{},streams:map[uint64]*Stream{1:{},3:{}}}
        c.cfg.defaults()
        c.cfg.IdleTimeout=0
        c.cfg.Client=n%5!=0
        c.pv.SRTT=time.Duration(n*729%69000)*time.Microsecond
        c.pv.RTTVar=time.Duration(n*439%18600)*time.Microsecond
        c.ptoCount=n%4
        if n%3==0 {c.keepIn=37*time.Second}
        for i:=0;i<16;i++ {
            now:=time.Now()
            c.pingDue=false
            c.lastSendAt=now
            c.lastRecv=now.Add(time.Duration(i%3)*5*time.Millisecond)
            if i==0 || i==9 {c.asks(c.streams[1],true)}
            if i==1 {c.asks(c.streams[3],true)}
            if i==2 || i==11 {
                c.asks(c.streams[1],false)
                c.expects(1452,[]frame{{typ:fStream,fin:n%9==0}})
            }
            if i==3 || i==12 {
                c.asks(c.streams[3],false)
                c.expects([]int{999,1000,1360,1361,1400,1452}[n%6],[]frame{{typ:fStream,fin:n%7==0}})
            }
            c.listed=0
            if i==7 {c.listed=17}
            due:=c.pingAt()
            delta:=int64(-1)
            if !due.IsZero(){delta=due.Sub(now).Microseconds();c.onTimers(due)}
            fmt.Println("ping",n,i,delta,c.pingDue)
        }
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestLullTrace$' -v ./internal/stream) >"$work/all" || { cat "$work/all"; exit 1; }
grep -E '^(ping) ' "$work/all" >"$work/go.out"
cargo test --locked --lib streams::lull::lull_trace -- --nocapture | grep -E '^(ping) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 2048
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 2,048 Streams quiet deadlines and PING decisions"
