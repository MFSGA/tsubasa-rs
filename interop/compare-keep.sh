#!/usr/bin/env bash
# Compare periodic path choices and next checks with the Go tunnel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/keep.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/link/keep_trace_test.go" <<'GO'
package link
import (
    "testing"
    "fmt"
    "time"
    "github.com/AFK-in-RL/tsubasa/crypto"
    "github.com/AFK-in-RL/tsubasa/sizing"
    "github.com/AFK-in-RL/tsubasa/internal/cc"
)
func TestKeepTrace(t *testing.T) {
    key:=make([]byte,32)
    for _,short:=range []bool{false,true}{
        a,err:=crypto.NewInitiator(key)
        if err!=nil{t.Fatal(err)}
        b:=crypto.NewResponder(key)
        if !short {a.Announce(0); b.Announce(0)}
        hello,err:=a.Hello()
        if err!=nil{t.Fatal(err)}
        reply,_,err:=b.Accept(hello)
        if err!=nil{t.Fatal(err)}
        session,err:=a.Finish(reply)
        if err!=nil {t.Fatal(err)}
        l,err:=New(session,sizing.Window{},1452,0)
        if err!=nil {t.Fatal(err)}
        if l.Has(crypto.Cap312)!=short{t.Fatal("negotiated header")}
        l.ps.multi.Store(true)
        now:=time.Now().Add(time.Second)
        ms:=time.Millisecond
        for i,trip:=range []int{25,20,14,0} {
            l.ps.send[i].open=true
            if trip>0{
                e:=l.paths[i].est
                e.OnSend(1,1200,now.Add(-time.Duration(trip)*ms),cc.Offered,false)
                e.OnAck(cc.Ack{Ctr:1,Number:1,Packets:1,Bytes:1200},now)
                if e.MinRTT()!=time.Duration(trip)*ms{t.Fatal(i,e.MinRTT())}
            }
        }
        for n:=0;n<1024;n++{
            for i:=0;i<4;i++{
                s:=&l.ps.send[i]
                age:=0
                if i>0 {age=[]int{0,1,1999,2000,2001,4000}[(n*13+i*7+n/11)%6]}
                sent:=(n*47+i*91+n/7)%601
                s.lastSend.Store(now.Add(-time.Duration(sent)*ms).UnixNano())
                l.paths[i].dataAt=now.Add(-time.Duration(age)*ms)
                s.dead=i>0 && (n*(i+3)/17)%7==1
                s.asked=0
            }
            w,d:=l.KeepOpen(now,250*ms)
            id:=-1
            if len(w)>0{id=int(crypto.Path(w))}
            fmt.Println("beat",short,n,id,d.Microseconds())
        }
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestKeepTrace$' -v ./link) >"$work/all" || { cat "$work/all"; exit 1; }
grep -E '^(beat) ' "$work/all" >"$work/go.out"
cargo test --locked --lib session::routes::keep::keep_trace -- --nocapture | grep -E '^(beat) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 2048
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 2,048 send timers and keepalive path selections"
