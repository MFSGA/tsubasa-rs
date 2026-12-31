#!/usr/bin/env bash
# Inject a synthetic clock into both rate controllers, independent of the kernel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
work=$(mktemp -d "$PWD/target/bucket.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
export GOMODCACHE="$PWD/target/go-mod"
cat > "$work/internal/cc/trace_test.go" <<'GO'
package cc
import ("fmt";"testing";"time";"math")
func TestComparePacer(t *testing.T) {
    now:=time.Unix(1,0)
    p:=NewPacer(0)
    p.last=now
    p.now=func()time.Time{return now}
    p.sleep=func(d time.Duration){now=now.Add(d)}
    for i:=0;i<1024;i++{
        rate:=[]float64{0,19300,72580,541190,1.5e6,13e6,200e6,5e6}[i%8]
        n:=[]int{0,1,75,588,1174,1400,4901,65507,32768}[(i/8)%9]
        now=now.Add(time.Duration(i*1254937%4500000))
        start:=now
        drop:=p.Pace(rate,n,50*time.Millisecond)
        if !drop {p.Spend(22+i*159%1632)}
        fmt.Println("pace",i,p.Held(),drop,now.Sub(start).Nanoseconds(),int64(math.Round(p.tokens*1000)))
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestComparePacer$' -v ./internal/cc) |grep '^pace ' >"$work/go.out"
cargo test --locked --lib session::datagrams::tests::credit_trace -- --nocapture | grep '^pace ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 1024
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 1,024 send deadlines, holds, drops and wire charges"
