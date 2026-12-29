#!/bin/sh
# The formatter's output at a baseline revision (default origin/main) over the
# imported Java corpora, to review what a change does to real code.
#
#   tools/baseline.sh build [revision]
#     Recreates tools/import/.imports/.baseline: builds the CLI at the revision
#     in a temporary directory into `jolt`, copies the corpora into `input/`,
#     and formats them into `output/` (width 80) and `output-w100/` (Spring at
#     width 100). `bench/spring-framework` is a copy of Spring for timing.
#     Needs the corpora (`mise run` imports them).
#
#   tools/baseline.sh compare <jolt binary> [suffix]
#     Formats the inputs with another binary into `output-<suffix>/` and
#     prints how many files differ from the baseline per corpus
#     (`mise run jref --input ... --expected ...` reports them file by file).
set -eu
cd "$(dirname "$0")/.."
root=$PWD

imports=$root/tools/import/.imports
base=$imports/.baseline
corpora="google-java-format palantir-java-format prettier-java spring-framework openjdk commonmark-spec"

build() {
  revision=$(git rev-parse --verify "${1:-origin/main}^{commit}")
  for corpus in $corpora; do
    [ -d "$imports/$corpus" ] || {
      echo "missing corpus $imports/$corpus" >&2
      exit 1
    }
  done
  tree=$(mktemp -d)
  trap 'rm -rf "$tree"' EXIT
  git archive "$revision" -o "$tree/sources.tar"
  tar -xf "$tree/sources.tar" -C "$tree"
  mkdir -p "$root/target/baseline"
  if [ -f "$tree/workspace.blood" ]; then
    (cd "$tree" && blood build jolt_cli.main --release -o "$root/target/baseline/jolt")
  else
    # Historical baselines can name a revision whose build requires Cargo.
    (cd "$tree" && CARGO_TARGET_DIR="$root/target/baseline" cargo build --release -p jolt_cli)
    cp "$root/target/baseline/release/jolt" "$root/target/baseline/jolt"
  fi
  rm -rf "$base"
  mkdir -p "$base/bench"
  cp target/baseline/jolt "$base/jolt"
  echo "$revision" >"$base/revision"
  for corpus in $corpora; do
    mkdir -p "$base/input/$corpus"
    cp -a "$imports/$corpus/." "$base/input/$corpus/"
  done
  format "$base/jolt" output
  cp -a "$imports/spring-framework" "$base/bench/spring-framework"
}

# The reference suites contain deliberately invalid Java. Accept exit 2
# only when every error is a syntax diagnostic and the run finished.
run_formatter() {
  log=$1
  shift
  "$@" >"$log" 2>&1 && return 0
  code=$?
  if [ "$code" -eq 2 ] &&
    grep -Eq '^Reformatted [0-9]+ of [0-9]+ files? in ' "$log" &&
    grep -Eq ':[0-9]+:[0-9]+: java\.(lex|parse)\.' "$log" &&
    ! grep -Evq ':[0-9]+:[0-9]+: java\.(lex|parse)\.|^Reformatted |^[0-9]+ files? could not be formatted$' "$log"; then
    return 0
  fi
  cat "$log" >&2
  exit "$code"
}

# Formats the inputs with $1 into `$2/` and `$2-w100/`. Files with syntax
# errors are left untouched.
format() (
  # The walker also reads global Git ignores (for example, a rule for tags
  # hides Spring's Java package named tags). Use a clean discovery root.
  mkdir -p "$base/home"
  export HOME="$base/home" XDG_CONFIG_HOME="$base/home"
  for corpus in $corpora; do
    out=$base/$2/$corpus
    rm -rf "$out"
    mkdir -p "$out"
    cp -a "$base/input/$corpus/." "$out/"
    run_formatter "$base/logs-$2-$corpus.txt" "$1" format --no-config "$out"
  done
  out=$base/$2-w100/spring-framework
  rm -rf "$out"
  mkdir -p "$out"
  cp -a "$base/input/spring-framework/." "$out/"
  run_formatter "$base/logs-$2-spring-w100.txt" "$1" format --no-config --line-width 100 "$out"
)

differences() {
  code=0
  diff -rq "$1" "$2" >"$base/differences.txt" || code=$?
  [ "$code" -lt 2 ] || exit "$code"
  echo "$3: $(wc -l <"$base/differences.txt") files differ"
}

compare() {
  suffix=output-${2:-new}
  case $suffix in
    output-[wW]100|*[!a-zA-Z0-9._-]*) echo "invalid baseline suffix" >&2; exit 2 ;;
  esac
  [ -f "$base/revision" ] || { echo "run tools/baseline.sh build first" >&2; exit 2; }
  format "$(realpath "$1")" "$suffix"
  for corpus in $corpora; do
    differences "$base/output/$corpus" "$base/$suffix/$corpus" "$corpus"
  done
  differences "$base/output-w100/spring-framework" "$base/$suffix-w100/spring-framework" "spring-framework (w100)"
}

case ${1:-} in
build) build "${2:-}" ;;
compare)
  [ $# -ge 2 ] || {
    echo "usage: $0 compare <jolt binary> [suffix]" >&2
    exit 2
  }
  compare "$2" "${3:-new}"
  ;;
*)
  echo "usage: $0 build [revision] | compare <jolt binary> [suffix]" >&2
  exit 2
  ;;
esac
