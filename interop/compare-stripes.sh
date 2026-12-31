#!/usr/bin/env bash
# Exercise unexported Go decisions in an ephemeral checkout. The source checkout is untouched.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/stripes.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/stream/compare_test.go" <<'GO'
package stream
import ("testing"; "fmt")
func TestComparePolicies(t *testing.T) {
 l:=&lane{}
 c:=&Conn{lane:l}
 for _,n:= range []int{1,32,63,64,65,100,128,255,256,257,400} {
    l.pv.BDP,l.pv.MSS=n*1400+12,1400
    fmt.Println("group",n,c.stripeSize())
 }
 for i:=0;i<128;i++ {
    n,lost:=17+i%37,i%3
    if i/19%2==1 {lost=1+i%15}
    l.loss.fates(n,lost)
    l.loss.uneven.fates(float64(n),float64(lost))
    fmt.Printf("share %d %.9f %.9f\n",i,l.loss.share,l.loss.sized(true,true))
 }
 for _,k:=range []int{1,4,8,16,64,128,192,256} {
    for _,cut:=range []int{1,2} {
      for _,rate:=range []int{0,1,5,10,50,150,330,500,750} {
        for i:=0;i<4;i++ {
            l.loss=lossShare{}
            l.loss.remember(float64(rate)/1000)
            s:=&stripe{k:k,members:make([]*sentPacket,k),on:l,uncut:cut==1,fly:k,size:1024,aim:bulk,ahead:true}
            if i>0 {s.aim=sure;s.tail=true}
            if i==2 {s.size=100;s.aim=certain}
            if i==3 {s.fly=k-1;s.ahead=false;s.tail=false}
            n:=0
            for c.stripeGrants(s,0,n) {n++}
            fmt.Println("budget",k,cut,rate,i,n)
        }
      }
    }
 }
}
GO
(cd "$work" && go test -count=1 -run '^TestComparePolicies$' -v ./internal/stream) | grep -E '^(group|share|budget) ' >"$work/go.out"
cargo test --locked --lib streams::policy::tests::policy_trace -- --nocapture | grep -E '^(group|share|budget) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 715
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 11 group limits, 128 loss samples, 576 stream repair decisions"
