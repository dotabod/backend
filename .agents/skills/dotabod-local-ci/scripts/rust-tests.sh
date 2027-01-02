# Runs what `cargo test --workspace` runs, with the test programs side by side. local-ci.sh runs
# this inside its `test` container.
set -eo pipefail
t=$SECONDS
cargo test --workspace --no-run --message-format=json 2>/tmp/build.err >/tmp/build.json || { cat /tmp/build.err; exit 1; }
echo "built in $((SECONDS-t)) s"; t=$SECONDS
perl -MJSON::PP -ne '$m=eval{decode_json($_)} or next; next unless $m->{reason} eq "compiler-artifact" && $m->{executable} && $m->{profile}{test}; ($d=$m->{manifest_path})=~s{/[^/]*$}{}; print "$d\t$m->{executable}\n"' /tmp/build.json > /tmp/programs
[ -s /tmp/programs ] || { echo "no test programs found"; exit 1; }
n=0; while IFS=$'\t' read -r dir program; do n=$((n+1)); ( s=$SECONDS; cd "$dir"; code=0; CARGO_MANIFEST_DIR="$dir" "$program" >/tmp/out.$n 2>&1 || code=$?; echo $code >/tmp/code.$n; echo "$(basename "$program") $((SECONDS-s)) s" >>/tmp/out.$n ) & done < /tmp/programs
( code=0; cargo test --workspace --doc >/tmp/out.doc 2>&1 || code=$?; echo $code >/tmp/code.doc ) &
wait
bad=0; for c in /tmp/code.*; do o=/tmp/out.${c##*.}; cat "$o"; [ "$(cat $c)" = 0 ] || bad=1; done
[ "$(ls /tmp/code.* | wc -l)" = "$((n+1))" ] || { echo "a test program did not finish"; bad=1; }
echo "$n test programs ran in $((SECONDS-t)) s"; exit $bad
