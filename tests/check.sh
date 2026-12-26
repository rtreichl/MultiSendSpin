#!/bin/bash
# Format, lints and all tests that need neither sound nor boards: tests/check.sh
# Everything runs in containers, so the computer only needs Docker.
set -u
export MSYS_NO_PATHCONV=1
cd "$(dirname "$0")/.."
root=$(pwd -W 2>/dev/null || pwd)
logs=$(mktemp -d)
docker build -q -t mss-build - >/dev/null <<'DOCKERFILE' || exit 1
FROM rust:1-trixie
RUN apt-get update && apt-get install -y --no-install-recommends libasound2-dev pkg-config cmake \
    && rustup component add rustfmt clippy
DOCKERFILE
# They share the whole folder of cargo, because its lock is there, too.
rust() { # NAME FOLDER COMMAND
    docker run --rm -v "$root:/src" -v mss-cargo-home:/cargo -v "mss-target-$1:/target" \
        -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target -w "/src/$2" mss-build sh -c "$3" >"$logs/$1" 2>&1
}
rust lint . 'cargo fmt --check && cargo clippy --all-targets --locked -- -D warnings' & lint=$!
rust test . 'cargo test --locked' & unit=$!
# The tests of our Sendspin fork, at the commit that Cargo.toml names.
rust library . 'set -e; set -- $(sed -n '\''s/^sendspin = .*git = "\(.*\)", rev = "\(.*\)".*/\1 \2/p'\'' Cargo.toml)
    git clone -q "$1" /tmp/library; cd /tmp/library; git checkout -q "$2"; cargo test' & library=$!
docker run --rm -v "$root:/w" -w /w/tests/js node:24-slim sh -c '[ -d node_modules ] || npm ci; npm test' >"$logs/ui" 2>&1 & ui=$!
failed=0
for part in lint:$lint test:$unit library:$library ui:$ui; do
    if wait "${part#*:}"; then echo "ok      ${part%%:*}"; else
        failed=1; echo "FAILED  ${part%%:*}"; tail -n 60 "$logs/${part%%:*}"
    fi
done
grep -h '^test result' "$logs/test" "$logs/library" | awk '{passed += $4; bad += $6} END {print passed " Rust tests passed, " bad " failed"}'
exit $failed
