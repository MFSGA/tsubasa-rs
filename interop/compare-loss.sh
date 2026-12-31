#!/usr/bin/env bash
# Exercise unexported Go decisions in an ephemeral checkout. The source checkout is untouched.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/loss.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/cc/loss_trace_test.go" <<'GO'
package cc
import ("fmt";"time";"testing")
func TestRouteLoss(t *testing.T){
    start:=time.Unix(10000,0)
    e:=NewAt(start)
    var pn,delivered uint64
    now:=start
    for n:=uint64(1);n<=768;n++ {
        now=now.Add(time.Duration(430+n*1163%41000)*time.Microsecond)
        if n%77==0 {now=now.Add(23*time.Second)}
        if n%7==0{e.Mark(int(n*7%16))}
        num,extra:=1+n*7%31,uint64(0)
        if n%17==0 {num,extra=0,1}
        for i:=uint64(0);i<num;i++ {
            pn++
            e.retag=true
            e.OnSend(pn,1200,now.Add(-time.Duration(100+i)*time.Microsecond),Offered,false)
            e.tagOf(e.sentAt(pn).tag).pushed=(pn*9+n)%7<2
        }
        delivered+=extra+num-num*(n%19)/53
        e.OnAck(Ack{Ctr:pn, Number:pn, Packets:delivered, Bytes:1200*delivered, RecvAt:now.Sub(start)},now)
        v:=e.View()
        l,_:=e.Loss()
        loss,samples:=e.OwnLoss()
        fmt.Printf("route %d %.6f %.6f %.6f %.6f %.6f %d %d\n",n,l,e.LossSamples(),loss,samples,max(min(v.OwnLoss,1),0),v.Fated,v.Lost)
        for id:=0;id<16;id++ {
            part,weight:=e.LossSince(id)
            fmt.Printf("since %d %d %.6f %.6f\n",n,id,part,weight)
        }
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestRouteLoss$' -v ./internal/cc) | grep -E '^(route|since) ' >"$work/go.out"
cargo test --locked --lib path::loss::loss_trace -- --nocapture | grep -E '^(route|since) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 13056
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 768 aggregate and unforced loss estimates, FEC counters and 12,288 comparison intervals"
