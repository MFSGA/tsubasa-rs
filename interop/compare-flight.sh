#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/flight.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/stream/clock_test.go" <<'GO'
package stream
import ("testing"; "fmt"; "time")
func TestCompareFlight(t *testing.T){
  lanes:=[]*lane{{id:0},{id:1},{id:2}}
  c:=&Conn{lane:lanes[0],ways:make([]uint64,3)}
  for i:=1;i<=512;i++{
    id:=(i*7/3)%3
    size:=80+i*123%1250
    c.unacked=append(c.unacked,&sentPacket{pn:uint64(i),on:lanes[id],size:size})
    c.listed+=size
    c.ways[id]=max(c.ways[id],uint64(max(i-i*17%24,0)))
    t:=&tally{next:uint64(max(i-5-i%35,0)),settled:uint64(max(i-27,0))}
    c.far.settled=t.settled
    c.settle(t)
    fmt.Println("prefix",i,c.listed)
  }
  now:=time.Now()
  c.cfg.Overhead=37
  c.cfg.Reads312=func()bool{return true}
  c.dgOut=[]outDatagram{{s:&Stream{id:1},b:[]byte{1}}}
  c.dgWait.Store(true)
  for i:=0;i<512;i++{
    c.pv.Window=5200
    c.pv.InFlight=i*119%12500
    c.briefOut=i*223%7100
    c.nextSend=now.Add(time.Duration([]int{0,2000,2001,4555,7999,8000,8001,10420}[i%8])*time.Microsecond)
    fmt.Println("allow",i,c.windowOpen(1300)&&(c.paceMaySend(now)||c.briefBorrows(now)))
  }
}
GO
(cd "$work" && go test -count=1 -run '^TestCompareFlight$' -v ./internal/stream) | grep -E '^(prefix|allow) ' >"$work/go.out"
cargo test --locked --lib streams::schedule::flight::tests::flight_trace -- --nocapture | grep -E '^(prefix|allow) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 1024
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 512 multi-path prefix settlements and 512 datagram windows and deadlines"
