#!/usr/bin/env bash
# Compare repair sizing before the first forward report with the Go tunnel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/basis.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/stream/basis_trace_test.go" <<'GO'
package stream
import (
    "testing"
    "fmt"
)
func TestBasisTrace(t *testing.T) {
    for i:=0;i<4096;i++ {
        l:=&lane{}
        c:=&Conn{lane:l}
        c.arr.passed=uint64([]int{0,5,23,74,239,512,689,4011}[i/16%8])
        c.arr.gone=c.arr.passed*uint64(3+i*47%375)/1000
        switch i/128%4 {
        case 1: l.loss.fates(1,0)
        case 2: l.loss.fates(23,2)
        case 3: l.loss.remember(0.04)
        }
        k:=[]int{1,4,8,16,36,64,128,237}[i/512]
        cut:=1+i/4%2
        which:=i%4
        q:=&stripe{k:k,members:make([]*sentPacket,k),on:l,uncut:cut==1,fly:k,size:1024,aim:bulk,ahead:true}
        if which!=0 {q.aim=sure;q.tail=true}
        if which==2 {q.aim=certain;q.size=100}
        if which==3 {q.tail=false;q.fly=k-1;q.ahead=false}
        k0:=0
        for c.stripeGrants(q,0,k0) {k0++}
        n:=2*cut
        pv:=c.sizing(l).sized(true,i&8!=0)
        conf:=sure
        if i&8!=0 {conf=certain}
        for n<16 && c.odds.covered(pv,cut,0,n)<conf {n++}
        fmt.Printf("basis %d %.9f %d %d %.9f\n",i,pv,k0,n,l.loss.share)
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestBasisTrace$' -v ./internal/stream) >"$work/all" || { cat "$work/all"; exit 1; }
grep -E '^(basis) ' "$work/all" >"$work/go.out"
cargo test --locked --lib streams::policy::tests::initial_trace -- --nocapture | grep -E '^(basis) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 4096
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 4,096 reverse-path loss estimates, initial budgets and probe counts"
