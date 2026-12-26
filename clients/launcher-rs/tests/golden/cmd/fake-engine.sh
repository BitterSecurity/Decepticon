#!/bin/sh
# Answers `inspect` for the containers of one stack with synthetic values.
[ "$1" = inspect ] || exit 2
id=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
digest=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
if [ "$3" = image ]; then
  printf '{"architecture":"arm64","digests":["private.example/image@sha256:%s","ghcr.io/bittersecurity/decepticon-langgraph@sha256:%s"]}\n' "$id" "$digest"
  exit 0
fi
case "$6" in
  decepticon-share-fixture-langgraph)
    printf '{"project":"support-fixture","image":"%s","image_ref":"ghcr.io/bittersecurity/decepticon-langgraph:2.2.1","memory":2147483648,"workspace_mount":true,"state":{"Status":"exited","OOMKilled":true,"ExitCode":137,"Health":{"Status":"unhealthy","Log":[{"Output":"private token"}]}}}\n' "$id" ;;
  decepticon-share-fixture-litellm)
    printf '{"project":"support-fixture","image":"private-image","image_ref":"ghcr.io/bittersecurity/decepticon-litellm:9.9.9","memory":-1,"state":{"Status":"private state","OOMKilled":false,"ExitCode":3}}\n' ;;
  decepticon-share-fixture-sandbox)
    printf '{"project":"","podman_project":"support-fixture","image":"sha256:%s","image_ref":"private.example/sandbox:1.0.0","memory":0,"workspace_mount":false,"state":{"Status":"running","ExitCode":0,"Health":{"Status":"healthy"}}}\n' "$id" ;;
  decepticon-share-fixture-time-window-resumer)
    printf '{"project":"other-project","image":"%s","memory":1,"state":{"Status":"running","OOMKilled":false}}\n' "$id" ;;
  *) echo "Error: No such object: $6 private" >&2; exit 1 ;;
esac
