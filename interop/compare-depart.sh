#!/usr/bin/env bash
# Exercise unexported Go decisions in an ephemeral checkout. The source checkout is untouched.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
export GOMODCACHE="$PWD/target/go-mod"
work=$(mktemp -d "$PWD/target/depart.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
cat >"$work/internal/stream/compare_test.go" <<'GO'
package stream
import ("testing";"fmt")
func TestCompareDepart(t *testing.T) {
    for i:=0;i<1024;i++{
        a,b:=&lane{id:0},&lane{id:1}
        k:=1+i*13%64
        n:=i*77%21
        laneID:=i%2
        paths:=[]*lane{a,b}
        s:=&stripe{on:paths[laneID],k:k,got:i*47%k,repGot:n/2,uncut:i%3==0,closed:true}
        for j:=0;j<k;j++ {
            s.members=append(s.members,&sentPacket{pn:uint64(5+2*j),on:s.on})
        }
        for j:=0;j<n;j++{
            s.reps=append(s.reps,&sentPacket{pn:uint64(170+j),on:paths[(i+j)%2]})
        }
        c:=&Conn{pn:200,ways:[]uint64{uint64(i*91%193),uint64(i*11%145)},stripes:[]*stripe{s}}
        c.laneGone(b)
        fmt.Println("depart",i,c.ways[0],c.ways[1],s.fly,s.repFly,s.cut(),s.missing(),max(0,s.need()))
    }
}
GO
(cd "$work" && go test -count=1 -run '^TestCompareDepart$' -v ./internal/stream) >"$work/all" || { cat "$work/all"; exit 1; }
grep '^depart ' "$work/all" >"$work/go.out"
cargo test --locked --lib streams::stripe::depart::tests::departure_trace -- --nocapture | grep '^depart ' >"$work/rust.out"
test "$(wc -l <"$work/go.out")" -eq 1024
diff -u "$work/go.out" "$work/rust.out"
echo "Matched 1,024 Go path departures, source and repair counts, and missing symbols"
