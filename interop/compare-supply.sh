#!/usr/bin/env bash
# Inject a synthetic clock into both rate controllers, independent of the kernel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
work=$(mktemp -d "$PWD/target/rate.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
export GOMODCACHE="$PWD/target/go-mod"
cat > "$work/internal/cc/trace_test.go" <<'GO'
package cc
import ("fmt";"testing";"time")
func TestCompareSupply(t *testing.T) {
 t0:=time.Unix(33,0)
 clock:=New()
 for i:=0;i<512;i++{
    e:=New()
    if i%4!=0 {e.rate.minRTT=40*time.Millisecond}
    e.srtt=40*time.Millisecond
    if i%13==0 {e.srtt=0}
    e.last.Bytes=uint64(i*1783)
    e.ackSum=uint64(i*117)
    e.sum=e.ackSum+uint64(i*311%65537)
    e.queue=time.Duration([]int{0,7000,12000,12001,31000}[i%5])*time.Microsecond
    if i%11!=0 {e.Held(t0)}
    e.Offer(-1,t0.Add(time.Duration(i*137%407)*time.Millisecond))
    offered:=e.limitedUntil
    e.Dry()
    fmt.Println("supply",i,offered,e.limitedUntil)
    clock.Gap(time.Duration(1+i*739283%4900000))
    fmt.Println("margin",i,clock.rate.keep().Nanoseconds())
 }
}
GO
(cd "$work" && go test -count=1 -run '^TestCompareSupply$' -v ./internal/cc) | grep -E '^(supply|margin) ' >"$work/go.out"
cargo test --locked --lib pacing::supply_trace -- --nocapture | grep -E '^(supply|margin) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 1024
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 512 application supply and idle transitions and 512 pacing margins"
