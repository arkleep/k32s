#!/bin/zsh
set -e
cd "$(dirname "$0")"
if [[ $# != 0 && ( $# != 2 || $1 != --flash || -z $2 ) ]]; then
  echo "usage: $0 [--flash PORT]" >&2
  exit 1
fi
. ./env.sh
R=target/xtensa-esp32s3-espidf/release
ELF=$R/examples/s3_probe
MCU=esp32s3 ESP_IDF_SDKCONFIG_DEFAULTS=sdkconfig.s3-probe \
  cargo build --locked --release --example s3_probe --features s3-probe --target xtensa-esp32s3-espidf
esptool --chip esp32s3 elf2image --flash-mode dio --flash-freq 80m --flash-size 4MB --elf-sha256-offset 0xb0 -o $ELF.bin $ELF
[ $(wc -c < $ELF.bin) -le 1048576 ] || { echo "probe exceeds the 1 MiB factory partition"; exit 1; }
if [ $# = 0 ]; then
  echo "Built $ELF.bin"
  exit 0
fi
esptool --chip esp32s3 --port "$2" -b 460800 write-flash 0x0 $R/bootloader.bin 0x8000 $R/partition-table.bin 0x10000 $ELF.bin
exec python -I -m esp_idf_monitor -p "$2" --target esp32s3 --toolchain-prefix xtensa-esp32s3-elf- $ELF
