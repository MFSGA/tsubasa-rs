#!/usr/bin/env bash
# Compare active path selection clocks with the Go tunnel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/carry.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/link/carry_trace_test.go" <<'GO'
package link
import (
    "testing"
    "fmt"
    "time"
    "github.com/AFK-in-RL/tsubasa/crypto"
    "github.com/AFK-in-RL/tsubasa/sizing"
)
func TestCarryTrace(t *testing.T) {
    l,e:=New(&crypto.Session{},sizing.Window{},1452,0)
    if e!=nil {t.Fatal(e)}
    l.OpenPath(1)
    for i:=0;i<1024;i++ {
        now:=time.Now()
        ps:=&l.ps
        ps.lastData.Store(now.UnixNano())
        ps.lastEval=now
        l.Carry(i%3)
        us:=[]int{0,249999,250000,250001,i*1237%450000}[i%5]
        l.evaluatePaths(now.Add(time.Duration(us)*time.Microsecond))
        fmt.Println("cap",i,ps.carry.Load(),ps.lastEval.Sub(now).Microseconds())
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestCarryTrace$' -v ./link) >"$work/all" || { cat "$work/all"; exit 1; }
grep -E '^(cap) ' "$work/all" >"$work/go.out"
cargo test --locked --lib session::routes::limits::limit_trace -- --nocapture | grep -E '^(cap) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 1024
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 1,024 active-path evaluation times and policy changes"
