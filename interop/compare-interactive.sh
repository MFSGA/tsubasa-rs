#!/usr/bin/env bash
# Exercise unexported Go decisions in an ephemeral checkout. The source checkout is untouched.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/interactive.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive "$(<interop/upstream.rev)" | tar -xf - -C "$work"
cat >"$work/internal/stream/compare_test.go" <<'GO'
package stream
import ("testing";"fmt";"time")
func TestCompareInteractive(t *testing.T) {
  now:=time.Unix(1,0)
  for i:=0;i<512;i++{
    c:=newConn(Config{Client:true,Send:func(uint8,[]byte,bool)error{return nil},Reads312:func()bool{return i/16%4!=3},MaxPacket:func()int{return 1400}})
    s,err:=c.Open("echo.test:7")
    if err!=nil{t.Fatal(err)}
    c.fillStream(s,nil,1400,nil)
    _,err=s.Write(make([]byte,80))
    if err!=nil{t.Fatal(err)}
    c.busiest,c.worth=20000,4096
    s.lately=[]uint64{0,9999,10000,13000}[i%4]
    s.answer=[]uint64{0,4095,4096,6500}[i/4%4]
    c.ready=[]*Stream{s}
    c.fill(nil,1400,nil)
    c.lane=&lane{}
    c.pv.SRTT=time.Duration(1000+i*1793%31000)*time.Microsecond
    c.pv.Pacing=[]float64{0,625000,16e6,100e6}[i/7%4]
    c.stripeAdd(nil,&sentPacket{pn:1,at:now},make([]byte,101),0,true,false)
    wait:=int64(0)
    if c.beside {wait=c.briefDue.Sub(now).Nanoseconds()}
    st:=c.stripes[0]
    st.size=513
    if i%5==0{st.size=512}
    st.members=make([]*sentPacket,1+i%9)
    fmt.Println("interactive",i,c.sooner,c.beside,wait,st.sure()==certain,appendMember(nil,0,c.beside,0)[0])
  }
}
GO
(cd "$work" && go test -count=1 -run '^TestCompareInteractive$' -v ./internal/stream) >"$work/all" || { cat "$work/all"; exit 1; }
grep '^interactive ' "$work/all" >"$work/go.out"
cargo test --locked --lib streams::stripe::interactive::interactive_trace -- --nocapture | grep '^interactive ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 512
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 512 Go interactive priorities, deadlines, confidence classes and markers"
