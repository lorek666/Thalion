#!/bin/sh
set -eu
. ./calc.sh
result="$(add 2 3)"
test "$result" -eq 5
printf '1 test(s) passed\n'
