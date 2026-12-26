#!/bin/sh
# Records its arguments, input and environment for the compose golden test.
log() { printf '%s\n' "$*" >> "$FAKE_LOG"; }
log "\$ $*"
log "  stack=$DECEPTICON_STACK_NAME project=$DECEPTICON_COMPOSE_PROJECT profiles=$COMPOSE_PROFILES user=$DECEPTICON_LITELLM_USER timeout=$DECEPTICON_STARTUP_TIMEOUT_SECONDS admin=$BHCE_DEFAULT_ADMIN_PASSWORD workspace=$DECEPTICON_ENGAGEMENT_WORKSPACE"
for argument in "$@"; do
  case "$argument" in *decepticon-ops-labels-*) log "  labels=$(cat "$argument")" ;; esac
done
case "$*" in
  *"--profile mobile config --services") echo "  bad override " >&2; exit 15 ;;
  *"--profile "*" config --services") printf 'postgres\nworkload-a\n\nworkload-b\n' ;;
  *"config --services") printf 'postgres\n' ;;
  *"psql"*) log "  sql=$(cat)"; echo f ;;
  *"--profile cloud"*" up "*) echo out; echo err >&2; exit 3 ;;
  "ps -aq --filter"*workload=phishing) ;;
  "ps -aq --filter"*) printf 'c1\nc2\n' ;;
esac
