#!/usr/bin/env bash
# Compare overdue feedback probes with the Go tunnel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/alarm.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/link/alarm_trace_test.go" <<'GO'
package link
import (
    "testing"
    "fmt"
    "time"
    "github.com/AFK-in-RL/tsubasa/crypto"
    "github.com/AFK-in-RL/tsubasa/sizing"
    "github.com/AFK-in-RL/tsubasa/internal/cc"
)
func TestAlarmTrace(t *testing.T) {
    for c:=0;c<64;c++ {
        l,err:=New(&crypto.Session{},sizing.Window{},1452,0)
        if err!=nil {t.Fatal(err)}
        at:=time.Now()
        period:=[]int64{0,1000,20000,250000,500000}[c%5]
        l.timed.Store(true)
        l.ps.every.Store(period*1000)
        for i:=0;i<24;i++ {
            n:=1+(i*113+c*203)%1452
            now:=at.Add(time.Duration(i*(730+c*591))*time.Microsecond)
            if i%9==0 && (i>0 || c%3!=0) {l.pathAcked(0,now)}
            l.ps.noteSend(0,n,now)
            s:=&l.ps.send[0]
            deadline:=int64(-1)
            if start:=s.dueFrom.Load(); start>0 {
                var d due
                l.probes(onClock(now,start),&d)
                if d.IsZero() {t.Fatal("probe not scheduled")}
                deadline=d.Sub(at).Microseconds()
            }
            v:=cc.View{SRTT:time.Duration((c*551+i*401)%35000)*time.Microsecond,RTTVar:time.Duration((c*25+i*730)%10000)*time.Microsecond}
            fmt.Println("overdue",c,i,deadline,answerTime(v).Microseconds())
        }
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestAlarmTrace$' -v ./link) >"$work/all" || { cat "$work/all"; exit 1; }
grep -E '^(overdue) ' "$work/all" >"$work/go.out"
cargo test --locked --lib session::routes::alarm::alarm_trace -- --nocapture | grep -E '^(overdue) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 1536
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 1,536 report alarm times and answer intervals"
