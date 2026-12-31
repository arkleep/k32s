# ESP32 isolation: what the hardware does

Measured on the ESP32-WROVER-E (chip revision 3.0, 8 MB PSRAM) with ESP-IDF 6.1.1 on 2026-12-27. Core 1 ran the checks while core 0 kept using flash and PSRAM. Core 0 never saw a corrupted value.

## Answers for core 1

| Question | Answer |
|---|---|
| Do the core 0 isolation checks pass on core 1? | Yes: data RAM, MMU tables, process ID switch, GPIO, PSRAM, flash code |
| Can the gate back to process ID 0 sit in a kernel-only page? | Yes |
| Can core 1 open the code window without disturbing core 0? | Yes, if it is open only while a workload runs. See rules 1 and 2. |
| Is PSRAM isolated with both cores on? | Yes, in ESP-IDF's default cache mode |
| Does the kernel see what a workload wrote to PSRAM? | Only after the cache is written back. A second mapping shows stale data. |
| Are RTC memory and `0x60000000` blocked? | Yes. Core 1 can't reach RTC fast memory at all, even as the kernel. |
| Can core 0 reset a stuck core 1 on its own? | Yes, in about 130 us |
| Which status bits report a denied access? | See below: none for data RAM |

## Rules

1. **Give the kernel valid MMU entries for the code window** (core 1 table, entries 128-191). With invalid entries, core 1 hangs as soon as the window opens. This was the unexplained crash in the first round of tests.
2. **Close the code window before returning to the kernel, once core 1's cache is idle.** With the window open, a kernel instruction fetch can lock up core 1's cache at the moment ESP-IDF turns it off. Core 1 then waits forever for it to go idle. Whether it happens depends on where the code lands in memory, so the first C test missed it. The `APP_DRAM1` cache alarm (`DPORT_CACHE_IA_INT_EN_REG` bit 4) is also off, because it panicked on flash writes with the window open.
3. **Never use `Cache_Flush` with PSRAM in use.** It drops unwritten data. `esp_psram_extram_writeback_cache()` evicts everything safely.
4. **Write PSRAM entries to both cores' MMU tables.** The low 2 MB of the PSRAM window goes through core 0's cache and table, the high 2 MB through core 1's.
5. **Recover a stuck core 1 within 20 ms.** ESP-IDF's fix for a revision 3 cache bug makes core 0 wait for core 1 about 20 ms after core 1's last tick, so after that core 0 is frozen too and only the watchdog reset is left.
6. **Flash writes wait for core 1.** They hang while a workload masks interrupts, until rule 5 recovers it.
7. **Make the reset vector (`0x40000400`) a gate.** Core 1 keeps its process ID through a reset. Without the gate it restarts as the workload, can't run the kernel's restart code, and the whole node reboots.
8. **Freeze core 1 before resetting it, then check that it is still in the workload.** Otherwise the reset can hit kernel code.
9. **Keep workload vectors in IRAM.** With vectors in flash, core 1 sometimes hung on its way into one. Cause not found. IRAM ownership works in 8 KB pages, so the running workload owns one page, and switching workloads means copying the vectors again.
10. **Handle hardware loops on system calls.** When `syscall` is the last instruction of a loop, the kernel has to do the jump back itself.
11. **Read DPORT registers with ESP-IDF's reader.** A plain read can return garbage while the other core uses the peripheral bus.
12. **Run `memw` before jumping to the gate.** A store can still be waiting in the CPU. If the process ID changes first, the store goes to the kernel's memory at that address and the workload loses it. Without the `memw`, the good workload's memory was corrupted within a second.
13. **Take the workload vectors' page from `0x4009E000`, never from the heap.** Page ownership only exists in the first 128 KB of instruction RAM. When that was full, ESP-IDF's allocator returned a page from another block, where the page isn't protected and addresses run backwards, so filling it overwrote the heap. The page is now reserved, and the agent doesn't link when its code grows into it.
14. **Keep the heap away from core 1's ROM data** (`0x3FFE4350`-`0x3FFE5230`, and the stack below `0x3FFE7E30`). The boot ROM clears it when core 1 is reset, and ESP-IDF gives this memory to the heap.
15. **Take core 1 out of the workload before restarting the chip.** A software restart keeps core 1's process ID (rule 7), so core 1 can't start the new boot. The board then hangs for about 9 seconds until a watchdog resets it. The agent first blocks new entries into workloads, then resets core 1 into a small loop as the kernel. If core 1 fails to confirm kernel entry, the agent requests a full system reset through ROM. In a test with a workload that never waits, 6 of 6 restarts hung without this.

## Packed images

The agent can store multiple ELFs on the same 64 KiB physical flash page. Only the agent maps that page while loading an image. The packed workload's flash MMU entries are invalid and its flash code window stays closed. Its constants and mutable data live in its own PSRAM pages. Constants are writable inside that instance, so they cannot be used to protect data from the workload itself.

The first 1,280 bytes of the reserved 8 KiB IRAM page contain the exception vectors and return gate. The remaining 6,912 bytes hold code and literal pools at `0x4009E500`. The loader checks segment boundaries and permissions. It rejects images that combine this layout with flash segments.

Each packed instance has a zero-padded 6,912-byte code buffer on the agent heap. When the owner changes, the entry routine disables interrupts, replaces the whole program area and installs the incoming process ID. It clears the area for XIP workloads. The same owner can resume without recopying its program. This shares storage while keeping the other instances' bytes out of the running workload's address space. The limits on hostile code below still apply.

## Denied accesses are mostly invisible

| Access | What the chip reports |
|---|---|
| Kernel's or another workload's data RAM | Nothing. Loads return junk, stores are dropped. The exception is the end of the current kernel stack, where a watchpoint stops the workload. |
| Kernel instruction RAM, peripherals, RTC memory, unmapped addresses | A status bit that stays set until the next full reset, so at most one detection per boot |

A stray data access is therefore contained, but the workload that made it can't be identified or killed.

## How the kernel recovers a stuck core 1

Core 0 looks once per millisecond. If a workload has kept core 1 for 8 ms without an interrupt getting through, core 0 resets core 1, and the call that entered the workload returns `Stuck`. Other tasks on core 1 carry on. This is why FreeRTOS ticks at 1,000 Hz: the limit has to stay well under the 20 ms of rule 5.

## Self-test

```bash
agent/flash.sh /dev/cu.usbserial-54790253961 --selftest
```

Look for 40 passing cases, a final `RESULT PASS 0 failed` with at least one Wi-Fi scan, then `DONE`. Press Ctrl+] to leave the monitor. On 2026-12-29 the WROVER-E passed 40/40, completed 16 Wi-Fi scans and measured a median of 1,719 cycles per system call at 160 MHz.

The self-test puts the two packed ELFs in opposite halves of the last 64 KiB page of the agent partition. The script checks all three sizes before flashing. This leaves the blob directory and stored images intact. The optional `--channel-stress` mode runs the 20-second channel reproducer on both cores before the isolation suite. It deliberately uses the channel API described in [design.md](design.md).

Run `agent/flash.sh /dev/cu.usbserial-54790253961 --no-monitor` to restore the normal agent and retain the board's settings. Use `k32s node flash` to replace the settings from `node.toml` as well.

A good workload runs next to one that breaks a rule, 20 cases twice over, while core 0 scans for Wi-Fi networks. After every case it checks known values planted in kernel PSRAM, internal RAM, everything free around core 1's ROM data, and GPIO.

## Cost

CPU at 160 MHz, for one system call that does nothing (leave, handle, enter again):

| | Cycles | Time |
|---|---|---|
| Everything cached | about 1,700 | 11 us |
| With flash cache misses, about 1,560 cycles each | 2,900 to 7,100 (median of three builds) | 18 to 44 us |
| Extra when another workload ran in between | about 6,500 | 40 us |

The number of cache misses changes with where the linker puts the code.

## Limits

- **Buggy workloads only.** The CPU has a single privilege ring. Hostile code could jump to a gate with prepared registers and take over.
- **No floating point.** Its registers aren't saved, so workloads must be compiled with `-fp`.
- **Data starts at `0x3FA00000`**, not the `0x3F800000` in the plan, so that it goes through core 1's own cache. That limits a workload to 2 MB of RAM.
