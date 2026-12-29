#!/bin/zsh
set -e
cd "$(dirname "$0")"
. ./env.sh
setopt pipefail
PORT=${1:?serial port}; shift
FEATURES=(); PARTS=(); MONITOR=1; LIMIT=$((0x180000))
while [ $# -gt 0 ]; do
  if [[ $1 == --selftest || $1 == --channel-stress || $1 == --usblink ]]; then
    [ $#FEATURES = 0 ] || { echo "choose only one firmware mode"; exit 1; }
  fi
  case $1 in
    --selftest|--channel-stress)
      (cd ../workloads && cargo build --release)
      W=../workloads/target/xtensa-esp32-none-elf/release
      FEATURES=(--features ${1#--})
      LIMIT=$((0x180000 - 2 * 0x10000))
      for image in $W/steady $W/misbehave; do
        [ $(stat -f %z $image) -le 65536 ] || { echo "$image exceeds one flash page"; exit 1; }
      done
      PARTS+=(0x170000 $W/steady 0x180000 $W/misbehave) ;;
    --usblink) FEATURES=(--features usblink) ;;
    --config) PARTS+=(0xe000 $2); shift ;;
    --no-monitor) MONITOR=0 ;;
    *) echo "unknown option $1"; exit 1 ;;
  esac
  shift
done
R=target/xtensa-esp32-espidf/release
cargo build --release $FEATURES
esptool --chip esp32 elf2image --flash-mode dio --flash-freq 40m --flash-size 4MB --elf-sha256-offset 0xb0 -o $R/agent.bin $R/agent >/dev/null
python -I "$IDF_PATH/components/partition_table/gen_esp32part.py" --flash-size 4MB partitions.csv $R/partitions.bin
SIZE=$(stat -f %z $R/agent.bin)
echo "agent image: $((SIZE / 1024)) KB of $((LIMIT / 1024)) KB"
[ $SIZE -le $LIMIT ] || { echo "agent does not fit its partition"; exit 1; }
esptool --chip esp32 --port $PORT -b 921600 write-flash 0x1000 $R/bootloader.bin 0x8000 $R/partitions.bin 0x10000 $R/agent.bin $PARTS 2>&1 | grep -iE "error|verified|fatal"
if [ $#FEATURES = 0 ]; then
  mkdir -p target/flashed
  cp $R/agent target/flashed/agent.elf
  cp "$(ls -t $R/build/esp-idf-sys/*/out/sdkconfig | head -1)" target/flashed/sdkconfig
fi
[ $MONITOR = 0 ] || exec python -I -m esp_idf_monitor -p $PORT --target esp32 --toolchain-prefix xtensa-esp32-elf- $R/agent
