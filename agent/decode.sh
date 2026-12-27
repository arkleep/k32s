#!/bin/zsh
. "$(dirname "$0")/env.sh"
for a in $(grep -a "^Backtrace" "$1" | tail -1 | tr ' ' '\n' | grep -io "^0x4[0-9a-f]*"); do
  xtensa-esp32-elf-addr2line -pfiaCe "$(dirname "$0")/target/xtensa-esp32-espidf/release/agent" $a
done
