if command -v cygpath >/dev/null 2>&1; then
  EVAL_WS="$(cygpath -u "$EVAL_WS")"
  EVAL_OUT="$(cygpath -u "$EVAL_OUT")"
  export EVAL_WS EVAL_OUT
fi
