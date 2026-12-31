#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/copies.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/stream/lanes_trace_test.go" <<'GO'
package stream
import ("fmt";"time";"testing")
func TestCopies(t *testing.T){
 now:=time.Now()
 for n:=0;n<512;n++ {
    code:=0
    c:=&Conn{spread:1+n%4,out:&batch{}}
    c.cfg.MaxPacket=func()int{return 1452}
    c.cfg.Send=func(id uint8,p []byte,filler bool)error{
        if !filler || p[0]!=0 || p[2]!=fCopy || len(p)>1452 {t.Fatal("invalid copy")}
        code=10*code+int(id)
        return nil
    }
    for i:=0;i<4;i++ {
        l:=&lane{id:uint8(i),here:true}
        v:=&l.pv
        v.First,v.Window=46464,46464
        k:=(n+1)*(i+1)
        v.OwnLoss=float64(k%24)/100
        v.SRTT=time.Duration(10+k%45)*time.Millisecond
        v.Bandwidth=float64(1+k%11)*500000
        v.OutLeast=time.Duration(k%19)*500*time.Microsecond
        v.Out=v.OutLeast
        v.Heard=now.Add(-time.Duration(k%4*450)*time.Millisecond)
        c.lanes=append(c.lanes,l)
    }
    c.lane=c.lanes[0]
    c.twice(1,nil,make([]byte,(n*101)%1400+1),2e6,now)
    fmt.Println("copies",n,code)
 }
}
GO
(cd "$work" && go test -count=1 -run '^TestCopies$' -v ./internal/stream) | grep '^copies ' >"$work/go.out"
cargo test --locked --lib streams::lane::copy::copy_choices -- --nocapture | grep '^copies ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 512
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 512 short-packet copy decisions and path orders"
