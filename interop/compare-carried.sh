#!/usr/bin/env bash
# Compare the wire encoding of LINE with the Go tunnel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/carried.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive "$(<interop/upstream.rev)" | tar -xf - -C "$work"
cat >"$work/crypto/line_fixture.go" <<'GO'
package crypto
func LineFixture() *Session {return &Session{caps: CapLine | CapStream}}
GO
cat >"$work/link/carried_test.go" <<'GO'
package link
import (
    "testing"
    "fmt"
    "time"
    "github.com/AFK-in-RL/tsubasa/crypto"
    "github.com/AFK-in-RL/tsubasa/internal/cc"
    "github.com/AFK-in-RL/tsubasa/sizing"
)
func TestCarried(t *testing.T) {
    l,err:=New(crypto.LineFixture(),sizing.Window{},1452,0)
    if err!=nil{t.Fatal(err)}
    for i:=0;i<1024;i++ {
        l.SayLine(cc.Resume{Bandwidth:float64(i*982451653),MinRTT:time.Duration(i*109763)*time.Microsecond,
            Loss:float64(i%113)/100, Seen:float64(i%107)/100, All:float64(i*32452843)})
        wire:=l.gather(0,time.Now(),18,false)
        if len(wire)!=18 || wire[0]!=27 || wire[1]!=16 {t.Fatal(i,wire)}
        fmt.Printf("line %d [",i)
        for j,v:=range wire[4:] {if j>0 {fmt.Print(", ")};fmt.Printf("%02x",v)}
        fmt.Println("]")
    }
}
GO
(cd "$work"; go test -count=1 -run '^TestCarried$' -v ./link) >"$work/all" || { cat "$work/all"; exit 1; }
grep '^line ' "$work/all" >"$work/go.out"
cargo test --locked --lib session::carried::tests::line_trace -- --nocapture | grep '^line ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 1024
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 1,024 LINE fields for rate, RTT, loss and total delivery"
