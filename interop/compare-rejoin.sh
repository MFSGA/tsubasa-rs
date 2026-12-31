#!/usr/bin/env bash
# Compare restored paths after silence with the Go tunnel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/rejoin.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/cc/rejoin_trace_test.go" <<'GO'
package cc
import (
    "testing"
    "fmt"
    "time"
)
func TestRejoinTrace(t *testing.T) {
    start:=time.Unix(1800,0)
    now:=start
    e:=NewAt(start)
    var number,received uint64
    for n:=uint64(1);n<=4096;n++ {
        now=now.Add(time.Duration(3000+n*151%16384)*time.Microsecond)
        count:=1+23*n%37
        lost:=count*(n%17)/47
        gap:=n%9==1 && n>1 || n%23==0
        var late uint64
        if gap {
            now=now.Add(time.Duration(1+n*59%73)*time.Second)
            lost=count-1
            if n>2048 && n%2==0 { count,lost,late=0,0,1 }
        }
        if n%34==0 {e.Mark(2)}
        for i:=uint64(0);i<count;i++ {
            number++
            e.OnSend(number,1200,now.Add(-time.Duration(count-i)*time.Microsecond),Offered,false)
        }
        received+=count-lost+late
        if gap { e.SkipOutage() }
        e.OnAck(Ack{Ctr:number,Number:number,Packets:received,Bytes:1200*received,RecvAt:now.Sub(start)},now)
        v:=e.View()
        l,_:=e.Loss()
        own,weight:=e.OwnLoss()
        part,samples:=e.LossSince(2)
        fmt.Printf("rejoin %d %.7f %.7f %.7f %.7f %.7f %.7f %d %d\n",n,l,e.LossSamples(),own,weight,part,samples,v.Fated,v.Lost)
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestRejoinTrace$' -v ./internal/cc) >"$work/all" || { cat "$work/all"; exit 1; }
grep -E '^(rejoin) ' "$work/all" >"$work/go.out"
cargo test --locked --lib session::routes::rejoin::outage_trace -- --nocapture | grep -E '^(rejoin) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 4096
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 4,096 delivery, loss and path comparison samples across interruptions"
