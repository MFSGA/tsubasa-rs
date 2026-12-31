#!/usr/bin/env bash
# Compare path choices after a rest with the Go tunnel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/idle.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/crypto/idle_fixture.go" <<'GO'
package crypto
func IdleFixture() *Session {return &Session{caps: Cap312}}
GO
cat >"$work/link/idle_trace_test.go" <<'GO'
package link
import (
    "testing"
    "fmt"
    "time"
    "github.com/AFK-in-RL/tsubasa/crypto"
    "github.com/AFK-in-RL/tsubasa/sizing"
)
func TestRestTrace(t *testing.T) {
    l,err:=New(crypto.IdleFixture(),sizing.Window{},1452,0)
    if err!=nil {t.Fatal(err)}
    l.responder=true
    l.ps.multi.Store(true)
    ages:=[]int64{0,1,2000,2001,3000,18999,19999,20000,20001,22000,22001,32000}
    now:=time.Now()
    for n:=0;n<2048;n++ {
        steady,timed,dead:=n%4,(n*11/4)%16,(n*7/26)%16
        for i:=0;i<4;i++ {
            ms:=ages[(n*(i+1)+i*7+n/3)%len(ages)]
            l.paths[i].highAt=now.Add(-time.Duration(ms)*time.Millisecond)
            l.ps.send[i].open=true
            l.ps.send[i].dead=dead&(1<<i)!=0
        }
        l.ps.steady.Store(uint32(steady))
        l.ps.timed.Store(uint32(timed))
        l.ps.lastData.Store(time.Now().UnixNano())
        l.doubtPaths(now)
        paths,_,doubt:=l.StreamPaths(nil)
        mask:=0
        for _,id:=range paths {mask|=1<<id}
        fmt.Println("idle",n,l.ps.held.Load(),l.ps.doubt.Load(),mask,doubt)
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestRestTrace$' -v ./link) >"$work/all" || { cat "$work/all"; exit 1; }
grep -E '^(idle) ' "$work/all" >"$work/go.out"
cargo test --locked --lib session::routes::idle::idle_trace -- --nocapture | grep -E '^(idle) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 2048
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 2,048 idle path sets, latest arrivals and stale masks"
