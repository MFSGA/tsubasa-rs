#!/usr/bin/env bash
# Compare explicit and periodic KEEP answers with the Go tunnel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/opening.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/link/opening_trace_test.go" <<'GO'
package link
import (
    "testing"
    "fmt"
    "time"
    "github.com/AFK-in-RL/tsubasa/crypto"
    "github.com/AFK-in-RL/tsubasa/sizing"
)
func TestOpeningTrace(t *testing.T) {
    key:=make([]byte,32)
    a,err:=crypto.NewInitiator(key)
    if err!=nil{t.Fatal(err)}
    b:=crypto.NewResponder(key)
    a.Announce(crypto.Cap312)
    b.Announce(crypto.Cap312)
    hello,err:=a.Hello()
    if err!=nil {t.Fatal(err)}
    reply,rx,err:=b.Accept(hello)
    if err!=nil {t.Fatal(err)}
    tx,err:=a.Finish(reply)
    if err!=nil {t.Fatal(err)}
    out,err:=New(tx,sizing.Window{},1452,0)
    if err!=nil {t.Fatal(err)}
    in,err:=New(rx,sizing.Window{},1452,0)
    if err!=nil {t.Fatal(err)}
    for i:=0;i<512;i++ {
        path:=uint8(i%crypto.MaxPaths)
        want:=(i/crypto.MaxPaths)%2==0
        var msg []byte
        if want{msg=out.KeepaliveOn(path)}else{msg=out.sealWith(path,keepalive(i%8),0,true)}
        events,p,_,err:=in.DecodeOn(nil,msg,time.Now())
        if err!=nil {t.Fatal(err)}
        answer:=-1
        for _,e:=range events {
            if e.Type==EventAnswer{answer=int(e.Path)}
        }
        fmt.Println("hello",i,p,want,answer)
        if answer>=0 {in.TellOn(p)}
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestOpeningTrace$' -v ./link) >"$work/all" || { cat "$work/all"; exit 1; }
grep -E '^(hello) ' "$work/all" >"$work/go.out"
cargo test --locked --lib session::feedback::opening_trace -- --nocapture | grep -E '^(hello) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 512
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 512 explicit and periodic KEEP reply paths"
