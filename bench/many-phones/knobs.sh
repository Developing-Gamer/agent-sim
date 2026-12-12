#!/bin/bash
# knobs.sh NAME: host settings applied to running phones (no restart)
K=/sys/kernel/mm/ksm; D=/sys/kernel/debug/sched
reset() { echo 1 | sudo tee $K/run >/dev/null; echo 2800000 | sudo tee $D/base_slice_ns >/dev/null; echo 500000 | sudo tee $D/migration_cost_ns >/dev/null; echo 1000 | sudo tee $K/pages_to_scan >/dev/null; }
case $1 in
base) reset ;;
ksm0) reset; echo 0 | sudo tee $K/run >/dev/null ;;
slice1) reset; echo 1000000 | sudo tee $D/base_slice_ns >/dev/null ;;
slice6) reset; echo 6000000 | sudo tee $D/base_slice_ns >/dev/null ;;
mig0) reset; echo 0 | sudo tee $D/migration_cost_ns >/dev/null ;;
mig5) reset; echo 5000000 | sudo tee $D/migration_cost_ns >/dev/null ;;
ksmslow) reset; echo 100 | sudo tee $K/pages_to_scan >/dev/null ;;
*) echo "unknown $1"; exit 1 ;;
esac
