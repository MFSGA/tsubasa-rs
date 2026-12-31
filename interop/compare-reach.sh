#!/usr/bin/env bash
# Compare the sender length classifier and bitmap search with Go.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/reach.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/cc/ceiling_trace_test.go" <<'GO'
package cc
import ("fmt";"testing")
func TestLengthTrace(t *testing.T) {
 for c:=0;c<96;c++ {
    var ls lengths
    for r:=0;r<64;r++ {
        lost,bytes:=0,0
        for j:=0;j<1+(r*5+c*3)%45;j++ {
            k:=(j*3+r*5+c)%11
            n:=32+(c*83+j*197+r*11)%2016
            switch c%6 {
            case 0: n=300; if k<5 {n=1352}
            case 1: n=[]int{64,420,1412,440}[j%4]
            case 2: n=77; if k%2==0 {n=1439+j%4}
            case 3: n=83; if k<9 {n=1088+j*17}
            }
            ls.add(n,j<c%5)
            if (r<48 && (n>1273 || c%3==1 && n>=393 && n<=536)) || c%4>=2 && (j*173+r*23)%47==1 {
                lost++;bytes+=n
            }
        }
        ls.doubt(lost,bytes)
        vanished:=ls.judge(lost,bytes)
        fmt.Println("size",c,r,ls.suspect,vanished,ls.passes,ls.drops)
    }
 }
}
GO
(cd "$work" && go test -count=1 -run '^TestLengthTrace$' -v ./internal/cc) | grep '^size ' >"$work/go.out"
cargo test --locked --lib path::lengths::length_trace -- --nocapture | grep '^size ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 6144
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 6,144 length classifications"
cat >"$work/link/reach_trace_test.go" <<'GO'
package link
import (
    "fmt";"testing";"time"
    "github.com/AFK-in-RL/tsubasa/crypto"
    "github.com/AFK-in-RL/tsubasa/sizing"
    "github.com/AFK-in-RL/tsubasa/internal/cc"
)
func TestActiveTrace(t *testing.T) {
    now:=time.Now()
    for n:=0;n<256;n++ {
        l,err:=New(&crypto.Session{},sizing.Window{},1452,0)
        if err!=nil {t.Fatal(err)}
        ids:=[]uint8{}
        for id:=0;id<8;id++ {
            r:=&l.paths[id].reach
            r.over=1100+(id*83+n*17)%353
            r.under=r.over/2+48
            r.most=r.under
            if (n+id)%3==0 { r.came=r.most }
            if n&(1<<id)!=0 {ids=append(ids,uint8(id))}
        }
        l.ps.active.Store(&ids)
        l.asking.Store(true)
        l.lengths(now)
        mask:=0
        for id:=0;id<8;id++ {
            if l.paths[id].reach.most>0 {mask|=1<<id}
        }
        limit,_:=l.mostLocked()
        fmt.Println("active",n,mask,limit)
    }
}
func TestReachTrace(t *testing.T) {
 for c:=0;c<64;c++ {
    l,err:=New(&crypto.Session{},sizing.Window{},1452,0)
    if err!=nil {t.Fatal(err)}
    p:=l.paths[0]
    now:=time.Now()
    if c%2==1 {
        for i:=1;i<=14;i++ {
            p.est.OnSend(uint64(i),128,now,cc.Offered,true)
            if i==1 || i==14 {
                n:=uint64(i/2+1)
                p.est.OnAck(cc.Ack{Ctr:uint64(i),Number:uint64(i),Packets:n,Bytes:n*128},now.Add(time.Millisecond))
            }
        }
    }
    loss,_:=p.est.Loss()
    if (loss>0.125)!=(c%2==1){t.Fatal(loss)}
    r:=&p.reach
    for step:=0;step<20;step++ {
        if r.under==0 {*r=reach{under:774,over:1452,most:774}}
        cap:=[]int{508,527,629,774,1000,1111,1273,1399,1451,1452,934,1202,1360,988,1219,1420}[c/2%16]
        if c>=32 && step>=13 {cap=1452}
        r.tried=nil
        var bits [2]uint64
        for j:=0;j<10;j++ {
            n:=r.under+(r.over-r.under)*j/8
            if j==9 {n=r.under}
            if n<=cap && !(c>=32 && step%6==1) && (c*73+j*109+step)%23!=0 {bits[0]|=1<<(9-j)}
            r.tried=append(r.tried,tried{n:uint64(j+1),long:n})
        }
        r.take(10,bits)
        l.answerLocked(p,now)
        fmt.Println("reach",c,step,r.most,r.under,r.over,r.came,r.whole,r.guesses,r.rest.Milliseconds())
    }
 }
}
func TestGridTrace(t *testing.T) {
 for initial:=1200;initial<=1452;initial++ {
    l,err:=New(&crypto.Session{},sizing.Window{},1452,0)
    if err!=nil {t.Fatal(err)}
    p,now:=l.paths[0],time.Now()
    r:=&p.reach
    r.under,r.over=initial/2+reachRoom,initial
    r.most=r.under
    for step:=0;step<5;step++ {
        r.tried=nil
        var bits [2]uint64
        for j:=0;j<10;j++ {
            n:=r.under+(r.over-r.under)*j/8
            if j==9 {n=r.under}
            if n<=948 {bits[0]|=1<<(9-j)}
            r.tried=append(r.tried,tried{n:uint64(10*step+j+1),long:n})
        }
        r.take(uint64(10*step+10),bits)
        l.answerLocked(p,now)
        answered:=l.Reached()!=0
        fmt.Println("grid",initial,step,r.most,r.under,r.over,answered)
        if answered{break}
    }
 }
}
GO
(cd "$work" && go test -count=1 -run '^Test(Reach|Grid|Active)Trace$' -v ./link) >"$work/out" || { tail -20 "$work/out"; exit 1; }
grep '^reach ' "$work/out" >"$work/go.out"
cargo test --locked --lib reach::tests::reach_trace -- --nocapture | grep '^reach ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 1280
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 1,280 bitmap search, recovery and retry states"

grep '^grid ' "$work/out" >"$work/go.grid"
cargo test --locked --lib reach::tests::reach_grid_trace -- --nocapture | grep '^grid ' >"$work/rust.grid"
test "$(grep -c ' true$' "$work/go.grid")" -eq 253
diff -u "$work/go.grid" "$work/rust.grid"
echo "Matched 253 searches for the same ceiling with different starting sizes"
awk '$NF=="true" { n[$4]++ } END{for (k in n) print "Limit", k, n[k]}' "$work/go.grid" | sort

grep '^active ' "$work/out" >"$work/go.active"
cargo test --locked --lib reach::tests::active_trace -- --nocapture | grep '^active ' >"$work/rust.active"
test "$(wc -l <"$work/go.active")" -eq 256
diff -u "$work/go.active" "$work/rust.active"
echo "Matched 256 active path sets, provisional ceilings and send limits"
