#!/bin/sh
# Stands in for node: keeps what it was given and answers from files beside it.
here="${0%/*}"
printf '%s' "$1" > "$here/argument"
pwd > "$here/directory"
/bin/cat > "$here/input"
if [ -f "$here/sleep" ]; then
    exec /bin/sleep 5
fi
/bin/cat "$here/stdout"
/bin/cat "$here/stderr" >&2
exit "$(/bin/cat "$here/code")"
