#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/schedule.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/stream/clock_test.go" <<'GO'
package stream
import ("testing"; "fmt"; "time")
func TestRustSchedule(t *testing.T) {
 c:=&Conn{lane:&lane{}}
 c.cfg.defaults()
 for _,mtu:=range []int{384,1100,1452} {
    for i:=1;i<=40;i++ {
        fmt.Println("frequency",i*mtu,mtu,ackEveryFor(i*mtu,mtu))
    }
 }
 for _,rtt:=range []int{0,1,5,20,50,100,250} {
    for _,v:=range []int{0,1,3,20} {
        c.pv.SRTT,c.pv.RTTVar=time.Duration(rtt)*time.Millisecond,time.Duration(v)*time.Millisecond
        fmt.Println("probe",rtt,v,c.pto().Microseconds())
    }
 }
 start:=time.Now()
 for i:=0;i<64;i++ {
    c.paced(931+(i%5)*40,1e6,start.Add(time.Duration(i)*200*time.Microsecond))
    fmt.Println("paced",i,c.nextSend.Sub(start.Add(-2*time.Millisecond)).Microseconds())
 }
}
GO
(cd "$work" && go test -count=1 -run '^TestRustSchedule$' -v ./internal/stream) | grep -E '^(frequency|probe|paced) ' >"$work/go.out"
cargo test --locked --lib streams::schedule::tests::scheduling_trace -- --nocapture | grep -E '^(frequency|probe|paced) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 212
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 120 ACK intervals, 28 timeouts and 64 pacing deadlines"
