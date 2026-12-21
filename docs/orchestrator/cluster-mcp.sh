#!/bin/sh
# Call one ai-cluster MCP tool over plain HTTP, for clients that cannot connect
# the MCP server natively (for example cloud agents with only a shell).
#
# usage: cluster-mcp.sh TOOL [JSON_ARGS | @file.json]
#   cluster-mcp.sh cluster_status
#   cluster-mcp.sh submit_task @task.json
#   cluster-mcp.sh wait_tasks '{"ids":[12],"timeout_sec":90}'
#
# Auth: CLUSTER_MCP_TOKEN in the environment, or a proxy that adds the
# Authorization header for the host (an "HTTP secret" in the cloud settings).
# Keep wait_tasks timeout_sec at 90 or less: one request may last at most ~100 s.
set -eu
URL="${CLUSTER_MCP_URL:-https://cluster.routaterm.icu/mcp}"
TOOL="$1"
ARG="${2:-}"
[ -n "$ARG" ] || ARG='{}'
case "$ARG" in @*) ARGS=$(cat "${ARG#@}") ;; *) ARGS="$ARG" ;; esac
BODY=$(python3 -c 'import json,sys; print(json.dumps({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":sys.argv[1],"arguments":json.loads(sys.argv[2])}}))' "$TOOL" "$ARGS")
set -- -s --max-time 110 -X POST "$URL" -H "Content-Type: application/json" \
  -H "Accept: application/json, text/event-stream" -H "MCP-Protocol-Version: 2025-06-18"
if [ -n "${CLUSTER_MCP_TOKEN:-}" ]; then
  set -- "$@" -H "Authorization: Bearer $CLUSTER_MCP_TOKEN"
fi
curl "$@" --data-binary "$BODY" | python3 -c 'import json,sys
raw = sys.stdin.read()
# A streamed reply carries the JSON in "data:" lines.
lines = [l[5:].strip() for l in raw.splitlines() if l.startswith("data:")]
try:
    d = json.loads(lines[-1] if lines else raw)
except Exception:
    print("RAW:", raw[:500]); sys.exit(1)
r = d.get("result") or d
if "content" in r:
    print(("[isError] " if r.get("isError") else "") + "".join(c.get("text", "") for c in r["content"]))
else:
    print(json.dumps(d, ensure_ascii=False))'
