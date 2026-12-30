#!/bin/sh
# Measure core RSS + RPC latency on Linux. Usage: scripts/measure.sh [binary]
BIN=${1:-target/release/fusion-core}
"$BIN" & PID=$!
sleep 1
RSS=$(awk '/VmRSS/{print $2}' /proc/$PID/status 2>/dev/null)
echo "core pid=$PID rss_kb=${RSS:-unknown}"
curl -s -o /dev/null -w "health_ms=%{time_total}\n" http://127.0.0.1:60828/health || true
kill $PID 2>/dev/null; wait $PID 2>/dev/null
echo "core exited"
