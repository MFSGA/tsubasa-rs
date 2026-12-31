#!/usr/bin/env bash
# Compare alternating helper delivery windows with the Go tunnel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/rounds.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/stream/rounds_trace_test.go" <<'GO'
package stream
import (
    "testing"
    "fmt"
    "time"
)
func TestRoundsTrace(t *testing.T) {
    for i:=0;i<128;i++ {
        c:=&Conn{}
        start:=time.UnixMilli(5000)
        for j:=0;j<2+i%2;j++{
            l:=&lane{here:true,id:uint8(j),helps:j==2}
            l.pv.MinRTT=time.Duration(6+(i*13+j*7)%41)*time.Millisecond
            c.lanes=append(c.lanes,l)
        }
        c.main=c.lanes[0]
        a:=&c.trial
        a.of,a.began=c.lanes[1],start
        c.ask(start)
        for step:=0;step<96;step++ {
            now:=start.Add(time.Duration(step*11)*time.Millisecond)
            for j,l:=range c.lanes {
                k:=i+step*(j+2)
                lag:=(k*3+j*11)%70
                l.pv.Since=now.Add(-time.Duration(lag)*time.Millisecond)
                if k%13==0 {l.pv.Since=time.Time{}}
                if k%5!=0 {
                    l.pv.Delivered+=uint64(128+((k+3)*53+j*17)%4217)
                    l.pv.At+=time.Duration(4+k%15)*time.Millisecond
                }
            }
            if i%7==0 && step==23 {c.ask(now)}
            a.top=now.Sub(a.from)/a.trip%2==1
            c.weigh(now)
            fmt.Printf("rounds %d %d %v %d %.1f %d\n",i,step,a.top,a.n,a.sum+1e-7,a.says())
        }
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestRoundsTrace$' -v ./internal/stream) >"$work/all" || { cat "$work/all"; exit 1; }
grep -E '^(rounds) ' "$work/all" >"$work/go.out"
cargo test --locked --lib streams::lane::search::trial::rounds_trace -- --nocapture | grep -E '^(rounds) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 12288
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 12,288 alternating path credits, settled windows and trial results"
