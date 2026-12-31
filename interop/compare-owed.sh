#!/usr/bin/env bash
# Compare the space reserved for delivery samples with the Go tunnel.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/owed.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/crypto/feedback_fixture.go" <<'GO'
package crypto
func FeedbackFixture(short bool) *Session {
    s:=&Session{}
    if short {s.caps=CapBrief}
    return s
}
GO
cat >"$work/link/owed_test.go" <<'GO'
package link
import ("fmt";"testing";"github.com/AFK-in-RL/tsubasa/crypto")
func TestOwedTrace(t *testing.T){
    for i:=0;i<1024;i++ {
        mask:=uint16(i*37073+31415)
        if i%29==0 {mask=0}
        l:=&Link{sess:crypto.FeedbackFixture(i%2==1)}
        l.probed.Store(i%4>=2)
        l.ctl.owed.Store(uint32(mask))
        fmt.Println("owed",i,l.Owed())
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestOwedTrace$' -v ./link) | grep '^owed ' >"$work/go.out"
cargo test --locked --lib session::stream::owed_trace -- --nocapture | grep '^owed ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 1024
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 1,024 reservations for short and full path reports"
