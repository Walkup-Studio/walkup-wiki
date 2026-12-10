#!/usr/bin/env bash
set -euo pipefail

# The caller supplies the Compose command for a disposable pilot or a packaged release.
if "$@" up --detach --no-build --wait --wait-timeout 180; then
  exit 0
fi
"$@" ps --all
# Limit diagnostics to the service that failed to become healthy during startup.
for service in appflowy_cloud appflowy_worker gotrue; do
  container=$("$@" ps --all --quiet "$service")
  [[ -n "$container" ]] || continue
  status=$(docker inspect --format '{{.State.Status}} {{if .State.Health}}{{.State.Health.Status}}{{end}}' "$container")
  case "$status" in
    exited*|restarting*|*" unhealthy"*)
      docker logs --tail 35 "$container" 2>&1 | sed -E \
        -e 's#(postgres|postgresql|redis|https?)://[^[:space:]]+#<service-url>#g' \
        -e 's#eyJ[A-Za-z0-9_.-]+#<token>#g'
      ;;
  esac
done
exit 1
