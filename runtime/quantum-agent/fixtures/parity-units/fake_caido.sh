#!/bin/sh
# Stands in for the Caido CLI in the recorded proxy tool cases. A word in the
# arguments picks the behaviour; otherwise it prints its arguments.
case "$*" in
*say-nothing*) printf ' \n\t\n' ;;
*say-json*) printf ' {"b": 1.50, "a": ["\303\251", null, 1e5], "b": 2}\n' ;;
*say-number*) printf '7' ;;
*say-crlf*) printf 'a\r\nb\rc\n' ;;
*say-latin1*) printf '\351' ;;
*fail-both*) echo out; echo '  err  ' >&2; exit 3 ;;
*fail-stdout*) echo ' only out '; echo ' ' >&2; exit 1 ;;
*fail-silent*) exit 255 ;;
*fail-long*) printf '\303\251%.0s' $(seq 600) >&2; exit 2 ;;
*die*) kill -KILL $$ ;;
*hang*) exec sleep 5 ;;
*warn*) echo noise >&2; echo '{"ok": true}' ;;
*) printf '<%s>\n' "$@" ;;
esac
