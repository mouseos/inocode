#!/usr/bin/env bash
# Runs every toolkit/renderer pair RUNS times; results go to out/results.jsonl, failures to out/failures.jsonl.
set -u
cd "$(dirname "$0")"
RUNS="${RUNS:-3}"
PY=python3
python3 -c "" 2>/dev/null || PY=python
EXE=""
case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) EXE=".exe" ;; esac
BIN="${CARGO_TARGET_DIR:-target}/release"
mkdir -p out
: > out/results.jsonl
: > out/failures.jsonl

run_one() {
  local bench="$1" renderer="$2" run="$3"
  local stdout_file="out/${bench}-${renderer}-${run}.out" stderr_file="out/${bench}-${renderer}-${run}.err"
  timeout 240 "$BIN/${bench}${EXE}" "$renderer" > "$stdout_file" 2> "$stderr_file"
  local code=$?
  local line
  line="$(grep '^{' "$stdout_file" | tail -n 1)"
  if [ "$code" -eq 0 ] && [ -n "$line" ]; then
    echo "$line" >> out/results.jsonl
    echo "ok   $bench $renderer run $run: $line"
  else
    "$PY" - "$bench" "$renderer" "$run" "$code" "$stderr_file" >> out/failures.jsonl <<'PY'
import json, sys
bench, renderer, run, code, err = sys.argv[1:]
tail = open(err, encoding="utf-8", errors="replace").read()[-1500:]
print(json.dumps({"bench": bench, "renderer": renderer, "run": int(run), "exit_code": int(code), "stderr_tail": tail}))
PY
    echo "FAIL $bench $renderer run $run (exit $code)"
    tail -n 20 "$stderr_file"
    return 1
  fi
}

for pair in "slint-bench femtovg" "slint-bench femtovg-wgpu" "slint-bench software" "egui-bench wgpu" "egui-bench glow"; do
  set -- $pair
  for run in $(seq 1 "$RUNS"); do
    # A renderer that cannot start on this machine fails the same way every time; skip its other runs.
    run_one "$1" "$2" "$run" || break
  done
done
