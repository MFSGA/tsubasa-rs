#!/usr/bin/env bash
# Compare upload watermark timers with the Go tunnel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/mark.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/stream/mark_trace_test.go" <<'GO'
package stream
import (
    "testing"
    "fmt"
    "time"
)
func TestMarkTrace(t *testing.T) {
    now:=time.Unix(5,0)
    for n:=0;n<4096;n++{
        var c Conn
        c.cfg.Client=n%4!=0
        if n%5==0 {c.live=1}
        c.lastMember=uint64(n*71%1001)
        delta:=n%91
        if int(c.lastMember)>delta{c.markHeard(c.lastMember-uint64(delta))}
        c.markHeard(uint64(n%13))
        if n%7!=0 {c.markDue=now.Add(time.Duration(n%3-1)*time.Millisecond)}
        c.pingDue=n%29==0
        c.markTimer(now)
        fmt.Println("mark",n,c.unmarked(),c.pingDue,c.markDue.IsZero())
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestMarkTrace$' -v ./internal/stream) >"$work/all" || { cat "$work/all"; exit 1; }
grep -E '^(mark) ' "$work/all" >"$work/go.out"
cargo test --locked --lib streams::watermark::mark_trace -- --nocapture | grep -E '^(mark) ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 4096
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 4,096 idle watermark releases and clock transitions"
