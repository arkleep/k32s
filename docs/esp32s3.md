# ESP32-S3 bring-up

The Rust probe builds with ESP-IDF 6.1.1. Hardware verification is pending. The probe runs independently of the cluster. It never loads an ELF, grants access to World 1 or changes permission registers. The scheduler continues to reject ESP32 images on other chips.

## Run the probe

From the repository root, build and test without a board.

```sh
cargo test --locked -p sandbox
agent/s3-probe.sh
```

The script generates `agent/target/xtensa-esp32s3-espidf/release/examples/s3_probe.bin`. It uses the agent's Rust toolchain and lockfile, a separate target directory and `agent/sdkconfig.s3-probe`. The current configuration assumes octal PSRAM and at least 4 MiB of DIO flash. Check the module before flashing.

On a dedicated ESP32-S3 test board, the following command replaces its bootloader, partition table and app. Set `PORT` to its USB serial port. A normal ESP32 uses a different bootloader offset and cannot run this image.

```sh
agent/s3-probe.sh --flash "$PORT"
```

Capture the output through `DONE` and leave the monitor with Ctrl+]. Record the module, chip revision, reported sizes, split lock, and the flash and PSRAM access control registers. A successful run ends with `RESULT PASS dual-core PSRAM and physical layout only`.

Core 0 allocates two aligned pages, translates their virtual addresses with ESP-IDF and checks that the physical pages are consecutive. It plants distinct patterns in both pages. Core 1 reads and replaces the second pattern, then core 0 checks both pages. The flash sample uses the physical page containing the probe's own code. All `PLAN` lines are hypothetical.

## What to verify next

The [ESP32-S3 Technical Reference Manual, sections 15.5.1–2](https://documentation.espressif.com/esp32-s3_technical_reference_manual_en.pdf#page=697) describes four regions each for external flash and PSRAM. Their physical starts must be aligned to 64 KiB. Internal SRAM split lines are separate. ESP-IDF enables the internal protection lock in the probe build.

The [layout calculation](../crates/sandbox/src/esp32s3.rs) divides each device into the active allocation and up to two inaccessible neighbors for World 1. It rejects partial pages. Two workloads with 32 KiB requests must never share a physical protection page. The current agent's 32 KiB billing and allocation rules still need an S3-specific decision after measurement.

Before enabling workloads, verify World 1 entry and return on core 1 while core 0 continues to use flash and PSRAM. Check access to planted values inside and outside each allocation, including after switching between two allocations with warm caches. Check that the kernel can still use the full device. Record denial behavior, fault delivery, recovery and switch cost. The dual-core probe alone establishes none of these isolation guarantees.
