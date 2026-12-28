#!/bin/zsh
set -e
cd "$(dirname "$0")"
. ./env.sh
setopt pipefail
PORT=${1:?serial port}; shift
FEATURES=(); PARTS=(); MONITOR=1
while [ $# -gt 0 ]; do
  case $1 in
    --selftest)
      (cd ../workloads && cargo build --release)
      W=../workloads/target/xtensa-esp32-none-elf/release
      FEATURES=(--features selftest)
      PARTS+=(0x190000 $W/steady 0x1B0000 $W/misbehave) ;;
    --usblink) FEATURES=(--features usblink) ;;
    --config) PARTS+=(0xe000 $2); shift ;;
    --no-monitor) MONITOR=0 ;;
    *) echo "unknown option $1"; exit 1 ;;
  esac
  shift
done
R=target/xtensa-esp32-espidf/release
cargo build --release $FEATURES
esptool --chip esp32 elf2image --flash-mode dio --flash-freq 40m --flash-size 4MB -o $R/agent.bin $R/agent >/dev/null
python -I "$IDF_PATH/components/partition_table/gen_esp32part.py" --flash-size 4MB partitions.csv $R/partitions.bin
SIZE=$(stat -f %z $R/agent.bin)
echo "agent image: $((SIZE / 1024)) KB of 1536 KB"
[ $SIZE -le $((0x180000)) ] || { echo "agent does not fit its partition"; exit 1; }
esptool --port $PORT -b 921600 write-flash 0x1000 $R/bootloader.bin 0x8000 $R/partitions.bin 0x10000 $R/agent.bin $PARTS 2>&1 | grep -iE "error|verified|fatal"
[ $MONITOR = 0 ] || exec python -I -m esp_idf_monitor -p $PORT --target esp32 --toolchain-prefix xtensa-esp32-elf- $R/agent
