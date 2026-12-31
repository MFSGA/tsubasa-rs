#!/usr/bin/env bash
# Exercise unexported Go decisions in an ephemeral checkout. The source checkout is untouched.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/helpers.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive "$(<interop/upstream.rev)" | tar -xf - -C "$work"
cat >"$work/internal/stream/compare_test.go" <<'GO'
package stream
import ("fmt";"testing";"time")
func TestCompareHelpers(t *testing.T) {
    now:=time.Now()
    buf:=make([]byte,70000)
    for i:=0;i<1024;i++{
        n:=1+(i*353%70000)
        a:=&Stream{}
        a.sendQ.push(buf[:n])
        c:=&Conn{cfg:Config{MaxPacket:func()int{return 1400}},ready:[]*Stream{a},backlog:uint64(n)}
        if i%3>0 {
            c.ready=[]*Stream{{lately:100},a}
            c.busiest=100
            c.backlog+=56000
        }
        for _,s:=range c.ready {s.c=c}
        for j:=0;j<3;j++ {
            l:=&lane{id:uint8(j),here:true,helps:j!=0}
            v:=&l.pv
            v.First,v.MSS=46464,1452
            v.Window=26000+j*4000
            c.widest=max(c.widest,v.Window)
            v.SRTT=time.Duration(12+j*7)*time.Millisecond
            v.RTTVar=time.Duration((i+3*j)%5)*time.Millisecond
            v.Bandwidth,v.Pacing=1e6+float64((i*43+129*j)%665)*1e4,2e6
            v.Filled=i%4!=0
            v.OutLeast=time.Duration((i*7+j*3)%17-5)*time.Millisecond
            v.Out=v.OutLeast+time.Duration((i+j*7)%11)*time.Millisecond
            v.InFlight=(i*257+j*4571)%41000
            v.OwnLoss=float64((i+j)%5)/100
            l.nextSend=now.Add(time.Duration((i+3*j)%8)*time.Millisecond)
            c.lanes=append(c.lanes,l)
        }
        c.main,c.lane=c.lanes[0],c.lanes[0]
        c.choose(1400,now)
        first,_:=c.first(1400,now)
        c.lane=first
        actual,behind:=first,false
        if first.full(1431,c.windows())||!c.paceMaySend(now) {
            if next:=c.another(first,1400,now);next!=nil {actual,behind=next,true}
        }
        fmt.Println("pick",i,c.main.id,first.id,actual.id,behind)
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestCompareHelpers$' -v ./internal/stream) >"$work/all" || { cat "$work/all"; exit 1; }
grep '^pick ' "$work/all" >"$work/go.out"
cargo test --locked --lib streams::lane::choice_trace -- --nocapture | grep '^pick ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 1024
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 1,024 three-path main, preferred and alternate send decisions"
