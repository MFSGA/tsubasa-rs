#!/usr/bin/env bash
# Exercise unexported Go decisions in an ephemeral checkout. The source checkout is untouched.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/queue.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/stream/compare_test.go" <<'GO'
package stream
import ("testing";"fmt")
func TestCompareQueue(t *testing.T) {
    q:=inbox{ready:make(chan struct{},1)}
    data:=make([]byte,2048)
    for i:=0;i<4096;i++{
        n:=1+i*709%2048
        limit:=4096+i*345%15623
        if i<880 {limit=600000}
        q.put(data[:n],0,uint64(limit))
        fmt.Println("inbox",i,len(q.q),q.bytes)
        if i>=880 && i%41==0 {q.take(nil,&buffers{},0)}
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestCompareQueue$' -v ./internal/stream) >"$work/all" || { cat "$work/all"; exit 1; }
grep '^inbox ' "$work/all" >"$work/go.out"
cargo test --locked --lib session::stream::queue_trace -- --nocapture | grep '^inbox ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 4096
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 4,096 receive queue admissions, drops and byte counts"
