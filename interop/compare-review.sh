#!/usr/bin/env bash
# Compare selective per-stripe gap handling with the Go tunnel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/review.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/stream/review_trace_test.go" <<'GO'
package stream
import (
    "testing"
    "fmt"
    "time"
)
func TestReviewTrace(t *testing.T) {
    now:=time.Unix(2,0)
    for n:=0;n<2048;n++ {
        k:=3+n*17%29
        high:=4*k
        next:=1+n*7%(high/2)
        settled:=1+n*31%(high+1)
        c:=&Conn{pn:uint64(high),live:4,ways:make([]uint64,3),cfg:Config{MaxPacket:func()int{return 1452},TailRepair:true}}
        t:=&tally{largest:c.pn,next:uint64(next),settled:uint64(settled),more:n%5==1}
        c.far=farState{t.largest,t.settled,t.next}
        paths:=[3]*lane{}
        for j:=range paths {
            c.ways[j]=uint64((n*13+j*41)%(high+2))
            paths[j]=&lane{id:uint8(j)}
            paths[j].loss.remember(float64((n*19+j*31)%237)/1000)
        }
        for j:=0;j<4;j++ {
            l:=paths[j%3]
            s:=&stripe{first:uint64(1+j),on:l,k:k,span:uint64((k-1)*4),fly:k,must:k,size:300*k,beside:j==3}
            below:=0
            for m:=0;m<k;m++ {
                pn:=1+j+4*m
                if pn<next {below++}
                s.members=append(s.members,&sentPacket{pn:uint64(pn),on:l,b:make([]byte,300),must:true})
            }
            if j==3 {c.openBrief=s} else {l.open=s}
            c.stripes=append(c.stripes,s)
            if (n+j)%7!=0 && (!t.more||j<=n/5%3) {
                got:=max(below,(n*41+j*17)%(k+1))
                t.stripes=append(t.stripes, heldStripe{first:s.first,packets:got})
            }
        }
        c.stripesHeld(t,now)
        c.stripesReview(now)
        for j,s:=range c.stripes {
            due:=0
            for c.stripeGrants(s,0,due){due++}
            fmt.Println("review",n,j,s.closed,s.missing(),due)
        }
    }
    for n:=0;n<4096;n++ {
        l:=&lane{}
        l.loss.remember(float64(n*19%473)/1000)
        k:=3+n*17%61
        fly:=n*37%(k-1)
        miss:=1+n*47%min(k-fly,9)
        s:=&stripe{on:l,k:k,must:k,size:300*k,closed:true,fly:fly,got:k-fly-miss,
            tail:n%3==1, beside:n%7==0, uncut:n%7!=0&&n%5==2}
        s.repGot=n*73%(miss*s.cut()+3)
        s.repFly=n*13%(miss*s.cut()+5)
        s.members=make([]*sentPacket,k)
        var c Conn
        c.stripeReview(s,now)
        due:=0
        for c.stripeGrants(s,s.poke-due,s.repFly+due) {due++}
        fmt.Println("flying",n,due)
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestReviewTrace$' -v ./internal/stream) >"$work/all" || { cat "$work/all"; exit 1; }
grep -E '^(review|flying) ' "$work/all" >"$work/go.out"
cargo test --locked --lib streams::stripe::review::review_trace -- --nocapture | grep -E '^(review|flying) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 12288
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 8,192 selective stripe closures, missing counts and 4,096 reactive repair grants"
