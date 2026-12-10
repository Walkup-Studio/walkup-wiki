#!/bin/bash

set -euo pipefail

BASELINE_COUNT=847
CURRENT_COUNT=$(cargo tree --locked -p client-api | wc -l)

echo "Expected dependency count (baseline): $BASELINE_COUNT"
echo "Current dependency count: $CURRENT_COUNT"

if [ "$CURRENT_COUNT" -gt "$BASELINE_COUNT" ]; then
    echo "Dependency count has increased!"
    exit 1
else
    echo "No increase in dependencies."
fi
