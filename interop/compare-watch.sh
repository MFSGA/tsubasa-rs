#!/usr/bin/env bash
# Compare path probe retry timing and arrival loss with the Go tunnel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/watch.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/link/watch_trace_test.go" <<'GO'
package link
import (
    "testing"
    "fmt"
    "time"
    "github.com/AFK-in-RL/tsubasa/crypto"
    "github.com/AFK-in-RL/tsubasa/sizing"
    "github.com/AFK-in-RL/tsubasa/internal/cc"
)
func TestWatchTrace(t *testing.T) {
    l,err:=New(&crypto.Session{},sizing.Window{},1452,0)
    if err!=nil {t.Fatal(err)}
    at:=time.Now()
    ps:=&l.ps
    s:=&ps.send[0]
    for n:=0;n<32;n++ {
        var in cc.Tally
        var high,rx uint64
        for i:=0;i<64;i++ {
            if i%7!=4 {high+=uint64(1+(i*19+n*11)%4)}
            rx++
            at=at.Add(time.Duration((i*1767+n*831)%32141)*time.Microsecond)
            in.Add(high,rx,at)
            loss,obs,_:=in.Loss()
            fmt.Printf("in %d %d %.6f %.6f\n",n,i,loss,obs)
            out,back:=way{float64(n%5),float64(n*23+6),float64(i%4),float64(i*7)},way{float64(i%8),float64(i*3+9),float64(n%7),float64(n*19)}
            s.dead=false
            s.need=questionsToDeath(out,back)
            s.wait=time.Duration(20+n*2)*time.Millisecond
            s.asked=i+1
            s.askedAt=at
            now:=at.Add(time.Duration(i*7%115)*time.Millisecond)
            busy,rest:=i%3==1,i%3==0
            if busy {ps.lastData.Store(now.UnixNano())} else {ps.lastData.Store(0)}
            dead:=ps.deadLocked(0,now)
            ms:=s.wait.Milliseconds()
            if dead {
                if rest {ms=-1} else {ms=(ps.deadWaitLocked(s,now)-probeSlack).Milliseconds()}
            }
            fmt.Println("watch",n,i,s.need,dead,ms)
        }
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestWatchTrace$' -v ./link) >"$work/all" || { cat "$work/all"; exit 1; }
grep -E '^(in|watch) ' "$work/all" >"$work/go.out"
cargo test --locked --lib session::routes::watch::watch_trace -- --nocapture | grep -E '^(in|watch) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 4096
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 2,048 inbound loss samples and 2,048 unanswered probe deadlines"
