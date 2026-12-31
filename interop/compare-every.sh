#!/usr/bin/env bash
# Compare versioned report scheduling with the Go tunnel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/every.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/link/every_trace_test.go" <<'GO'
package link
import ("fmt";"time";"testing")
func TestEveryTrace(t *testing.T){
    var l Link
    for _,us:=range []int64{0,1,8000,9999,10000,10001,20000,40000,500000,2000000} {
        l.ctl.round.Store(us*1000)
        for i:=1;i<=12;i++ {fmt.Println("again",us,i,l.retell(i).Microseconds())}
    }
    for _,period:=range []int64{0,1,2000,20000,50000,250000,500000} {
        for _,elapsed:=range []int64{0,1,1999,2000,19999,20000,249999,250000,500000} {
            for _,n:=range []uint64{0,32,1452,3199,3200,3201,6000} {
                fmt.Println("worth",period,elapsed,n,worthTelling(time.Duration(elapsed)*time.Microsecond,period*1000,n))
            }
        }
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestEveryTrace$' -v ./link) | grep -E '^(again|worth) ' >"$work/go.out"
cargo test --locked --lib every::tests::every_trace -- --nocapture | grep -E '^(again|worth) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 561
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 120 declaration retry times and 441 report thresholds"
