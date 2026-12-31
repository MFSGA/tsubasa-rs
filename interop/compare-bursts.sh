#!/usr/bin/env bash
# Exercise unexported Go decisions in an ephemeral checkout. The source checkout is untouched.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/bursts.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/stream/compare_test.go" <<'GO'
package stream
import (
    "fmt"
    "time"
    "testing"
    "github.com/AFK-in-RL/tsubasa/internal/cc"
)
func TestRustBursts(t *testing.T) {
    for a:=0;a<12;a++ {
        h:=haste{}
        for n:=0;n<64;n++ {
            now:=time.Now()
            v:=cc.View{SRTT:time.Duration(3+a*15)*time.Millisecond, MSS:1200, Bandwidth:float64(n%5)*90000}
            h.begin(750000+float64(a)*10000,3000000,now)
            worst:=h.worst()
            packets:=40
            if n%13==7 {packets=5}
            for j:=0;j<packets;j++ {
                h.sent(1200,j%5!=2,now.Add(time.Duration(j*(a+1))*75*time.Microsecond))
            }
            h.sent(800,false,now.Add(time.Second))
            loss:=(n%9+a)%5
            if (n/3+a)%5==1 || n%8==4 {loss=9}
            h.fates(20,loss,&v)
            if n%2==1 {h.end(&v)}
            if (n+a)%4==1 {v.Queue=12*time.Millisecond}
            h.fates(32,loss,&v)
            h.end(&v)
            fmt.Printf("burst %d %d %.3f %.3f %t %t %.3f %d %d %d %.6f %d\n",a,n,h.pace,h.rate,h.more,h.held,h.again,h.after,h.well,h.ill,worst,len(h.past))
        }
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestRustBursts$' -v ./internal/stream) | grep '^burst ' >"$work/go.out"
cargo test --locked --lib streams::burst::burst_trace -- --nocapture | grep '^burst ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 768
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 768 short-write pacing, loss, queue and backoff decisions"
