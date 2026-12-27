# k32s design conversation

---

# User · 2026-12-26 20:29

I want to build something like K8s for ESP32. It will work the following way: agents run on FreeRTOS ESPs and periodically ask for pending workloads from the control plane which is going to be my laptop, if there is a workload to run, they will download the ELF binary from the control plane via local network and run the ELF binary as a FreeRTOS task with CPU and RAM constraints. Both the agent and the control plane should be written in Rust

Use the [$grill-me](/Users/rflx/.agents/skills/grill-me/SKILL.md) skill

---

# Claude · 2026-12-26 20:29

I'll load the skill and check what's already in the project.

This is feasible. Here's what I found that affects the design:

- **ELF loading already exists.** Espressif's `elf_loader` component (v2.1.0) relocates and runs ELFs on the ESP32, S2, S3, C5, C6, C61, P4 and S31. It can also stream an image, so the whole file never has to sit in RAM.
- **FreeRTOS has no containers.** Tasks share one address space, and there's no built-in CPU quota or per-task heap limit. We'd have to build both, and a bad pointer in a workload can still crash the whole node.
- **Your machine is partly ready.** The `esp` Rust toolchain and ESP-IDF v6.1.1 are installed, but `espflash` and `ldproxy` aren't. `esp-idf-sys` describes its ESP-IDF 6.0 support as "basic compatibility".

## Round 1

❓ **Q1** - **Purpose**: Is this a learning project or proof of concept, rather than something that will run real devices unattended? This decides how much we spend on security, recovery and upgrades.

➡️ Yes, a proof of concept with a clean architecture. The first milestone is one command on the laptop that gets an ELF running on a real board, with its status reported back.

---

❓ **Q2** - **Hardware**: Can we target only the ESP32-S3 with PSRAM (e.g. N16R8, with 8 MB)? If you already own boards, which exact models, and how many?

- **S3:** two cores, so the agent and Wi-Fi can stay on core 0 and workloads on core 1. ELFs can run from PSRAM.
- **C6:** a simpler RISC-V chip, but it has one main core and no PSRAM. Loading ELFs also means turning off a memory protection setting.
- **Mixed chips:** each workload needs a build per architecture, plus scheduling that matches them.

➡️ Yes, S3 with PSRAM only. We'd still include a `chip` field in the protocol so others can be added later.

---

❓ **Q3** - **Agent foundation**: Should the agent use Rust `std` on ESP-IDF (`esp-idf-svc`), accepting some C underneath? The alternative is bare-metal `no_std` Rust (`esp-hal`), which isn't built on ESP-IDF's FreeRTOS and can't use `elf_loader` as is.

➡️ Yes, `std` on ESP-IDF, pinned to a 5.5.x release instead of your installed 6.1.1. All the code we write would be Rust, while FreeRTOS, Wi-Fi and possibly the loader stay in C.

---

❓ **Q4** - **Trust model**: Can we assume workloads are trusted code that may be buggy, but not malicious? Real isolation from hostile code would point to a WebAssembly runtime instead of native ELFs.

➡️ Yes, trusted but buggy. Limits catch leaks and runaway loops. Memory corruption may reboot the node, and the control plane has to detect that and recover.

---

❓ **Q5** - **Meaning of the CPU limit**: When a workload uses up its CPU budget, should it be slowed down rather than fully stopped?

- **Demote:** drop it to the lowest priority until the next period. Other work is protected, but it can still use idle CPU.
- **Suspend:** a true hard cap, like a Kubernetes CPU limit. However, suspending a task that holds a lock, such as the heap's, can deadlock the node.

➡️ Yes, demote. For example, `cpu: 30%` would mean 30 ms of normal priority in every 100 ms.

---

❓ **Q6** - **Meaning of the RAM limit**: Should RAM be one hard number covering code, static data, stack and heap, checked before launch and enforced while running? We can enforce the heap part by pointing the workload's `malloc` at our own counting version when it's loaded.

➡️ Yes. The agent rejects a workload that can't fit, and `malloc` returns null once the limit is reached. This won't catch code that bypasses our allocator.

---

❓ **Q7** - **Orchestration scope**: Which Kubernetes ideas belong in v1? I'd separate them like this:

- **In:** node registration and heartbeats, declared desired state, one-off jobs and long-running services, restart policy, scheduling by free RAM and CPU, stop/delete, status and logs.
- **Out:** service discovery, workload networking abstractions, rolling updates, autoscaling, volumes, secrets, namespaces and a highly available control plane.

➡️ Yes, that split. Agents would poll for their full desired state and reconcile to it, rather than popping workloads off a queue. That way, a lost response or a reboot corrects itself on the next poll.

---

Reply with "yes" to accept everything, or just list the numbers you'd change. For Q2, I also need your board models and how many you have.

Round 2 will cover the workload language and ABI, the loader, the wire protocol, killing tasks safely, and control plane storage and CLI.

---

# User · 2026-12-26 20:41

## Answers:

Q3. Only Rust. Use Rust bindings for C libraries or create ones if needed

Q4. No. More info below

Q5. Like K8s. More info below

Yes to the rest

## Additional info:

We should implement isolation. Though risc-v and xtensa differ in some ways of isolating resources:

Protection	RISC-V (ESP32-C6)	Xtensa (ESP32-S3)

Memory isolation	PMP	Memory permission controller

Privilege separation	M-mode / U-mode	World Controller

Peripheral isolation	APM	Peripheral permission controller

System calls	ecall	Xtensa-specific transitions

CPU limits	Timer + scheduler	Timer + scheduler

RAM limits	Allocator + hardware protection	Allocator + hardware protection

Define a universal Rust trait for sandboxing, implementations for risc-v and xtensa will differ. Look up ways of isolating things on both architectures. Make sure the Rust trait uses static dispatch so that we add no overhead

Implement soft CPU limits using measured execution budgets.

   I would borrow Kubernetes' millicore convention.

CPU limit	Percentage of one core	Budget per 100 ms

50m	5%	5 ms

100m	10%	10 ms

250m	25%	25 ms

500m	50%	50 ms

1000m	100%	100 ms

ESP32 supports XIP (Execute in Place), which allows the CPU to execute instructions directly from external flash through its memory mapping and caching hardware. This is how ordinary ESP-IDF firmware executes most of its code. docs.espressif.com

What can live in flash?

ELF section	Flash	RAM	Purpose

.text	✅	Optional	Executable instructions

.rodata	✅	Optional	Constants, strings, lookup tables

.data	Initial values	✅	Mutable initialized variables

.bss	—	✅	Zero-initialized variables

Heap	—	✅	Dynamic allocations

Stack	—	✅	Function calls and local variables

1. Download the workload into a dedicated flash partition.

2. Verify its signature and integrity.

3. Validate its ELF layout.

4. Map executable code into the instruction address space.

5. Map constants into the data address space.

6. Allocate RAM for mutable sections, heap and stack.

7. Initialize the workload's execution context.

8. Start its FreeRTOS task.

Workloads can be written in any language as long as they use ESP-IDF and FreeRTOS APIs

ESP Privilege Separation will separate the workload from the device but not the workloads from each other. Instead of a static World 0 / World 1 split, the kernel dynamically updates the memory protection hardware inside the FreeRTOS context-switch hook (vTaskSwitchContext / traceTASK_SWITCHED_IN) so each task only sees its own stack and heap slice.

---

# Claude · 2026-12-26 20:41

Your isolation answer changes the most, so before asking anything else I'll check what the hardware and ESP-IDF actually support on both chips.

`XCHAL_MMU_RINGS 1` in the S3 core config is a major finding, because it means that CPU has no user/kernel split. I'll finish reading how Espressif's own framework dealt with that.

Your per-task protection design looks workable on the C6. The S3 can only do part of it, because its CPU has no privilege levels. This comes from ESP-IDF v6.1.1 source and Espressif's privilege separation repo, and I haven't tested any of it on a board.

## What I found

| | ESP32-C6 | ESP32-S3 |
|---|---|---|
| **Privilege** | Real M-mode and U-mode | One privilege ring (`XCHAL_MMU_RINGS 1`). World Controller filters memory access, not instructions, so a workload can still mask interrupts. |
| **Per-task memory** | 16 PMP entries, 4-byte granularity | Two movable data split lines, 256-byte aligned and shared by both cores. In practice, one workload runs at a time, on one core. |
| **PSRAM** | None | Four permission regions. I don't know if cached data bypasses them. |

- **The C6 needs its own boot setup.** Stock ESP-IDF uses all 16 PMP entries and locks most of them until reset. The bootloader locks some too, including peripheral access.
- **The context-switch hook isn't enough.** ESP-IDF saves registers on the interrupted task's own stack, so a workload could aim that write at kernel memory. We also need our own trap entry and a kernel stack per task.
- **Espressif's framework is only a reference.** It targets ESP-IDF 4.4.3, supports the C3 and S3 but not the C6, and was last updated in 2022.
- **`elf_loader` no longer fits**, since it loads code into RAM. Running from flash means writing our own loader in Rust.

I'm treating these as settled: Rust everywhere with bindings to C, a statically dispatched sandbox trait, millicores, and your 8-step launch sequence.

## Round 2

❓ **Q1** - **Chip order**: You accepted S3-only, but your notes cover both chips. Should we support both and build the C6 first? Which boards do you own, and how many?

➡️ Yes, C6 first, because it can prove the full design. The S3 follows behind the same trait.

---

❓ **Q2** - **S3 guarantee**: Is weaker isolation on the S3 acceptable, as long as it's explicit? It should contain stray memory accesses, but not hostile code.

➡️ Yes. Nodes report `isolation: strong` or `isolation: partial`, and workloads can require `strong`. If the S3 must resist hostile code, it needs WebAssembly instead of native ELFs.

---

❓ **Q3** - **Workload API**: Can "any language using ESP-IDF and FreeRTOS APIs" mean a supported subset? U-mode code can't call the kernel directly, so each function needs a system call that checks its pointers and handles. Espressif's table has about 166 entries.

➡️ Yes. Workloads link against our stub library, which keeps the original C signatures. v1 covers delays, queues, semaphores, time, logging, sockets and explicitly granted GPIO pins, with one task per workload. Interrupt handlers, critical sections and direct register access are out.

---

❓ **Q4** - **CPU limit behaviour**: Now that workloads are isolated, should we throttle as Kubernetes does, so a workload at its limit stops until the next 100 ms period? My deadlock concern goes away if we only pause it in user mode, never during a system call.

➡️ Yes. It's "soft" only in that a workload can overrun slightly, by a timer tick or the rest of a system call. Each workload declares a `request` for scheduling and a `limit` for throttling. The agent and Wi-Fi keep a reserve, initially 300m on the C6's single core.

---

❓ **Q5** - **Flash layout**: Can we use fixed-size workload slots, with addresses resolved once at install? The agent would verify the signature, patch addresses for that slot while writing, then store a hash of the result to check before each start.

➡️ Yes, starting with four 256 KB slots. Flash writes pause code running from flash, so other workloads will stutter during a deploy. I'd accept that in v1 and erase in small steps.

---

❓ **Q6** - **Signing**: Who signs workloads?

- **Control plane:** simple, but a compromised laptop can run anything.
- **Developer:** the CLI signs with a private key, and agents hold the public key. The control plane can't forge a workload.

➡️ Developer signing with Ed25519, and the public key built into the agent firmware.

---

❓ **Q7** - **First milestone**: Should we prove isolation before building any orchestration? It's the riskiest part and could change everything above it.

➡️ Yes. On a C6, run two U-mode tasks from flash. One tries to read the other's memory, write kernel memory, touch a peripheral, corrupt its stack pointer and loop forever. It passes if only that task is killed or throttled while the other task and Wi-Fi keep running.

---

This is the shape I have in mind for the trait, with the implementation chosen at compile time:

```rust
pub trait Sandbox {
    type Regions;                       // precomputed register values
    const ISOLATION: Isolation;         // Strong | Partial

    fn prepare(layout: &MemoryLayout) -> Result<Self::Regions, SandboxError>;
    /// Called on every context switch.
    unsafe fn activate(regions: &Self::Regions);
    unsafe fn enter_user(entry: usize, stack_top: usize) -> !;
}

#[cfg(target_arch = "riscv32")]
pub type Platform = riscv::PmpSandbox;
#[cfg(target_arch = "xtensa")]
pub type Platform = xtensa::WorldSandbox;
```

Dispatch costs nothing, but each context switch still pays for a few register writes. We'll measure that in the first milestone.

Reply "yes" to accept everything, or list the numbers you'd change. I need your board models either way. Round 3 will cover fault and restart handling, the wire protocol and node identity, and control plane storage and CLI.

Sources: [ESP Privilege Separation repo](https://github.com/espressif/esp-privilege-separation), [ESP-TEE on the C6](https://docs.espressif.com/projects/esp-idf/en/stable/esp32c6/security/tee/tee-advanced.html), [elf_loader](https://github.com/espressif/esp-iot-solution/tree/master/components/elf_loader)

---

# User · 2026-12-26 22:34

Round 2

Q1. Start with the C3 first, because it can prove the full design. The S3 follows behind the same trait.

Q2. Isn't there a way to isolate the workloads from each other and from the node on the S3? Anyway, let's go with the C3 first and then we'll find out

Q3. It must be done in a way so that existing code in any language can run with little to no changes. Let's make 2 modes: trusted and untrusted. If a workload is trusted, it will only have ram and cpu constraints but can access system calls, registers and other low level stuff with no boundaries at all. This will allow us to have support for both low level apps and higher level ones

Q5. These should be packed tightly next to each other. I mean, don't waste flash e.g. when a workload weighs, say, 128 kb but it occupies a 256 kb slot resulting in wasting 128 kb

Q6. Don't implement signing for now



Yes to the rest

Also save our conversation to a .md file as we talk

---

# Claude · 2026-12-26 22:35

I'll check whether the C3 supports the full design before building on it, and find this session's transcript so the log is exact.

The C3 has real PMP hardware, but stock ESP-IDF locks all 16 entries. I'll confirm that user mode works on this chip, and recheck my earlier claim about suspending a task that holds the heap lock.

The C3 works for this: Tock already runs user-mode apps on it using the PMP. I'll save this round to the log along with a note for future sessions.

The C3 can run your full isolation design, and starting there is a good choice. [Tock OS already runs user-mode apps on it](https://github.com/tock/tock/blob/master/chips/esp32-c3/src/chip.rs), using the PMP to give each process up to 7 memory regions.

## What I found

- **We need our own bootloader build.** Stock ESP-IDF locks all 16 PMP entries on the C3 until reset, starting in the bootloader.
- **The C3 has a CPU bug.** According to Tock's source, user mode faults unless it can execute the trap vector. The workaround costs 2 PMP entries and leaves 14 for us.
- **There's no PSRAM.** Workload data, heaps and stacks share about 384 KB of SRAM with Wi-Fi and the agent, so RAM will run out before flash does.
- **I got the heap example wrong in round 1.** ESP-IDF's heap lock disables interrupts, so a task can't be paused while holding it. The risk is real for other locks, such as the network stack's and the C library's.

**On the S3 (your Q2):** yes, there probably is a way, and I was too negative last time. World Controller and the memory split lines can keep a workload out of other workloads and the node. The remaining hole is a workload masking interrupts to hog its core, but the agent on core 0 could detect that and reset core 1. We'd need to test that on hardware.

## Round 3

❓ **Q1** - **Board**: Which C3 boards do you have, how many, and how much flash do they have? None is connected right now.

➡️ If you're buying, get two ESP32-C3-DevKitM-1 boards with 4 MB of flash. Two lets us test scheduling and node failure.

---

❓ **Q2** - **Running existing code**: Does "little to no changes" mean the source stays the same but is rebuilt with our toolchain? Finished firmware images can't run as they are, because they contain their own kernel and startup code.

➡️ Yes. `k32s build` takes a normal ESP-IDF project and keeps `app_main` as the entry point. It must use the agent's exact ESP-IDF version and config, because struct layouts depend on them, so the agent rejects mismatched builds.

---

❓ **Q3** - **Limits of untrusted mode**: Should untrusted workloads be able to create several tasks, since existing apps often do? They'd share one sandbox, RAM limit and CPU budget.

➡️ Yes, up to 8 tasks each. Code that uses interrupt handlers, critical sections or direct register access must run as trusted. `k32s build` flags what it can detect, and the agent kills the workload if it tries anyway.

---

❓ **Q4** - **Who can run trusted workloads**: With no signing, anyone on your network who impersonates the control plane gets full control of a node. Is a trusted home network an acceptable assumption for v1?

➡️ Yes, but nodes must opt in with `allowTrusted: true`, set over USB when flashing. We'd keep a SHA-256 check for corrupted downloads and leave room in the protocol for signatures.

---

❓ **Q5** - **CPU limits for trusted workloads**: Should trusted workloads be slowed rather than paused? They can hold system locks directly, so pausing one could freeze Wi-Fi or the agent.

➡️ Yes. Untrusted workloads stop until the next 100 ms period. Trusted ones drop to the lowest priority. Neither limit can stop trusted code that disables interrupts, so a hardware watchdog reboots the node.

---

❓ **Q6** - **Stopping and crashing**: Can we accept that force-stopping a trusted workload reboots the node? It may leave behind interrupts, timers and locks that we can't safely clean up.

➡️ Yes.

- **Untrusted:** killed immediately and fully cleaned up, with other workloads unaffected.
- **Trusted:** asked to stop, given 10 seconds, then the node reboots. A trusted crash also reboots the node.

---

❓ **Q7** - **Restarts**: Should we copy Kubernetes' restart behaviour?

➡️ Yes: `Always`, `OnFailure` or `Never`, with delays doubling from 1 second to 5 minutes. After three quick reboots in a row, a node starts without workloads and reports the problem, so a bad workload can't lock you out.

---

❓ **Q8** - **Packing flash**: Workloads can sit back to back in 4 KB steps, so each wastes less than 4 KB. Deleting them leaves gaps, though. When there's enough free flash but it's split up, can the agent reinstall workloads from the control plane to close the gaps?

➡️ Yes. Moving code in place would mean patching all its addresses again, and a power cut halfway could corrupt it. The affected workloads restart. Neighbours can share a 64 KB mapping page, but the PMP still keeps untrusted ones apart.

---

❓ **Q9** - **Protocol and joining**: Are plain HTTP and JSON fine, with raw bytes for ELF downloads?

➡️ Yes. Every 5 seconds, one request sends the node's status and returns its full desired state. A node counts as lost after 20 seconds of silence. Its ID comes from its MAC address, it finds the laptop by mDNS (with a fixed address as fallback), and Wi-Fi details are written over USB by `k32s node flash`.

---

❓ **Q10** - **Control plane and CLI**: Should it be one Rust binary with SQLite storage, driven by YAML like `kubectl`?

➡️ Yes, with `k32s server`, `build`, `apply`, `get`, `describe`, `logs` and `delete`. ELFs are stored by their SHA-256 hash. A manifest would look like this:

```yaml
kind: Service            # or Job
name: blinky
image: ./build/blinky.elf
mode: untrusted          # or trusted
replicas: 1
restart: Always
resources:
  requests: { cpu: 100m, memory: 32Ki }
  limits:   { cpu: 250m, memory: 48Ki }
grants:
  gpio: [8]
```

---

Reply "yes" to accept everything, or list the numbers you'd change. I need your board details for Q1 either way.

Round 4 should be the last. It will cover scheduling and what happens to workloads on a lost node, RAM accounting, log handling, agent updates, and the test plan and repo layout.

The conversation is saved in [docs/conversation.md](docs/conversation.md). I'll update it every round, using [a small export script](scripts/export-conversation.py) that reads this session's transcript. It holds your messages and mine, without the tool output.

---

# User · 2026-12-27 01:32

# 1

I just connected the board, try it out, it's the ESP32-WROVER-E. Let's build it for it first

# 5

No, CPU limits should work the same way as for untrusted workloads

# 8

Do it similarly to the following way, but don't use webassembly:


Here is a concrete walkthrough of what happens on an 8 MB ESP32-S3 node's flash layout (using the passive `ota_1` slot at `0x360000`, which gives 3,264 KiB of data space after the 64 KiB directory header) as you upload, run, delete, and re-upload `.wasm` blobs.
Step 1: Initial State (Empty Blob Store)
Assume `ota_0` holds the active firmware, so `ota_1` is free for blobs:
text

```
Offset (relative to data start)
0x000000                                                         0x330000 (3,264 KiB)
[                              3,264 KiB FREE                                     ]
```

Use code with caution.

* Directory: Empty (0 entries).
* `free` reported by API: `3,264 KiB` (largest contiguous block).

Step 2: Upload Two `.wasm` Blobs (`alpha` and `beta`)
You upload `alpha.wasm` (100 KiB) and `beta.wasm` (200 KiB):

* Because blobs are aligned to 64 KiB MMU pages, `alpha.wasm` rounds up to 128 KiB (two 64 KiB pages), and `beta.wasm` rounds up to 256 KiB (four 64 KiB pages).

text

```
0x000000       0x020000              0x060000                    0x330000
[ alpha (128K) ][    beta (256K)     ][         2,880 KiB FREE                    ]
```

Use code with caution.

* Directory sector updated: Records `alpha @ offset 0x000000 (size 100 KiB)` and `beta @ offset 0x020000 (size 200 KiB)`.
* Flash stall: Occurs only during the `PUT` upload while writing and erasing those sectors.

Step 3: Start a Pod from `alpha` and Delete `alpha`

1. You deploy a Pod with `image: wasm://blob/alpha`. The kubelet memory-maps `0x000000` directly into the ESP32's address space—zero RAM is copied for the bytecode.
2. While that Pod is still running, you run `DELETE /api/v1/nodes/<node>/proxy/blobs/alpha`.

What happens on flash:

* `kube32` writes a new 4 KiB directory sector that removes `alpha` from the list.
* `beta` is NOT moved or rearranged.
* Because the Pod still holds an open handle to `alpha`, those first 128 KiB are protected from overwrite until the Pod stops.

text

```
0x000000       0x020000              0x060000                    0x330000
[ alpha (open) ][    beta (256K)     ][         2,880 KiB FREE                    ]
  ^ unlinked in dir,
    held open by Pod
```

Use code with caution.
Step 4: Stop the Pod and Upload `gamma.wasm` (180 KiB)

1. You delete the `alpha` Pod (`kubectl delete pod alpha`). Its handle closes, so the 128 KiB gap at `0x000000` is now truly free.
2. Now you upload `gamma.wasm` (180 KiB, which needs 192 KiB / three 64 KiB pages).

What happens on flash:

* The gap at the beginning is only 128 KiB, which is too small for `gamma` (192 KiB).
* Instead of shifting `beta` down to make room, `kube32` places `gamma` in the next contiguous gap that fits—right after `beta`:

text

```
0x000000       0x020000              0x060000         0x090000   0x330000
[ 128 KiB FREE ][    beta (256K)     ][ gamma (192K)  ][    2,688 KiB FREE         ]
```

Use code with caution.

* Total free bytes: `128 KiB + 2,688 KiB = 2,816 KiB`.
* `free` reported by `GET /blobs`: `2,688 KiB` (because `GET /blobs` specifically reports the largest single blob that fits right now, not the sum of fragmented gaps).
* If you later upload `delta.wasm` (110 KiB -> 128 KiB aligned), it drops cleanly into that `128 KiB` hole at `0x000000`.


---

Yes to the rest


Also the control plane and worker nodes are going to be in a single local trusted network

---

# Claude · 2026-12-27 01:32

I'll identify the board first, then check what isolation the original ESP32 has. It's a different chip from both the C3 and the S3, so earlier findings may not carry over.

The backup is saved, and the original firmware used a stock Arduino-style layout. Next I'll write a small test that runs code as different process IDs and tries to break out in each way that matters.

It builds. I'll flash it and stop the capture as soon as the test finishes.

The leak is real: a page nobody configured read live PSRAM. So the kernel must invalidate every entry at boot. Next I'll find where this run stalled.

My guess was wrong: it still stalls with those interrupts off, so the fault is inside the table update. I'll bisect it on the board.

Flash execution breaks right after either the table writes or the IRAM1 unmask. One run with those steps separated will show which.

The table writes are fine. What breaks it is unmasking the user code window while the cache is running. ESP-IDF's bootloader only does that with the cache off, so I'll do the same.

NuttX never unmasks that window and still runs user code there, so the mask bit may only apply to the kernel. I'll drop the unmask and try.

Your board works, and its hardware can isolate workloads from each other and from the node. I tested this on the board itself, and all 22 isolation checks passed. It's an ESP32 rev 3.0 with 4 MB of flash and 8 MB of PSRAM.

The original ESP32 suits this better than the S3. It has a real MMU, with separate memory maps for six user process IDs.

## What I tested

| A workload tries to… | Result |
|---|---|
| Use its own SRAM, PSRAM and flash code | Works |
| Read or write another workload's memory | Blocked |
| Read or write kernel memory | Blocked |
| Change the MMU tables or make itself privileged | Blocked |
| Write GPIO registers | Blocked until granted |
| Mask interrupts to hog its core | **Not blocked** |

The test also turned up things we have to design around:

- **Unused PSRAM mappings leak.** By default they point at real memory, and ESP-IDF's "invalid" marker doesn't stop access. Pointing them at the workload's own memory fixed it.
- **Running from flash needs a switch.** The workload's code window has to open when it starts running and close when it stops, or the kernel crashes. Opening it takes about 4.5 µs.
- **Blocked accesses are silent.** Reads return junk and writes are dropped, so killing the offender needs an extra interrupt that I haven't tested.

I haven't tested both cores running together or real FreeRTOS task switching. Those come first in the build.

**Your board now runs my test firmware.** I backed up the original first, and this puts it back:

```bash
~/.espressif/tools/python/v6.1.1/venv/bin/esptool --port /dev/cu.usbserial-54790253961 -b 460800 write-flash 0 /Users/rflx/stuff/k32s/backups/wrover-original-4MB.bin
```

## Your answers

- **CPU limits (5):** trusted workloads will pause at their limit, just like untrusted ones. If one holds a FreeRTOS mutex at that moment, the pause waits until it lets go, which avoids most deadlocks. Locks built from plain semaphores aren't covered.
- **Flash (8):** your walkthrough fits this chip. The MMU protects flash in 64 KB pages, so rounding up to 64 KB is required here, and tighter packing isn't possible. Blobs never move, a deleted blob stays until its workload stops, and new ones go in the first gap that fits.
- **Network:** a single trusted local network, so v1 has no authentication or encryption.

## Round 4

❓ **Q1** - **Cores**: Should core 0 be reserved for the agent and Wi-Fi, with all workloads on core 1? Each node would then offer 1000m of CPU.

➡️ Yes. It's also the answer to a workload that masks interrupts: core 0 notices core 1 is stuck and resets it. Every workload on that node restarts, but the agent stays online. I still need to prove that reset works, and the fallback is rebooting the node.

---

❓ **Q2** - **RAM limits**: Should a workload's memory limit come from PSRAM, in 32 KB steps, covering its data, heap and stacks?

➡️ Yes. Faster internal SRAM is optional, requested as `sram: 16Ki` in 8 KB steps, because Wi-Fi needs most of it. A node runs at most six untrusted workloads.

---

❓ **Q3** - **Flash layout and agent updates**: Your example keeps blobs in the inactive firmware slot. On 4 MB, that means two slots of 1,984 KB, leaving 1,920 KB for blobs. Is it fine that updating the agent over Wi-Fi erases the blobs?

➡️ Yes. The agent downloads them again from the control plane after the update. The directory keeps two alternating copies, so a power cut can't corrupt it.

---

❓ **Q4** - **Scheduling**: Should the scheduler pick the node with the most free resources among those that fit?

➡️ Yes. A node fits if it has the right chip, allows the workload's mode, and has enough CPU, RAM, flash and process IDs. A GPIO pin can belong to only one workload at a time. If nothing fits, the workload stays `Pending` and `describe` says why.

---

❓ **Q5** - **Lost nodes**: When a node goes silent, should its services move to another node?

➡️ Yes, 60 seconds after it's marked lost. If it comes back, it's told to stop its copies, so two may briefly run at once. Jobs are rerun too, so they must tolerate running twice.

---

❓ **Q6** - **Logs**: Is it enough to keep recent logs only?

➡️ Yes. Each workload gets a 4 KB buffer on the node, sent with every poll, and the control plane keeps the last 1 MB. While you follow logs, that node polls every second.

---

❓ **Q7** - **Tests and repo layout**: Should it be one repo with shared Rust crates, tested on both the laptop and the real board?

➡️ Yes. The scheduler, blob store, ELF loader and protocol are plain Rust, tested on the laptop. The isolation checks get rewritten in Rust and run on the board over USB.

```text
crates/proto      messages shared by agent and server
crates/loader     ELF parsing and relocation
crates/blobstore  flash directory and gap allocation
crates/sandbox    the trait, plus one implementation per chip
crates/k32s       control plane and CLI
agent/            ESP32 firmware
sdk/              what workloads build against
examples/         sample workloads
```

---

❓ **Q8** - **Build order**: Does this order work for you?

➡️ Yes:

1. Two isolated workloads running from flash under FreeRTOS on your WROVER, with one misbehaving.
2. The agent polls the laptop, downloads an ELF and runs it.
3. CPU and RAM limits, restarts and logs.
4. Manifests, the scheduler and the full CLI.
5. Trusted mode, and `k32s build` for existing ESP-IDF projects.
6. The C3, then the S3.

---

This is the last planned round. If you say "yes" to everything, I'll treat the design as agreed and start on step 1.

The test code and its findings are in [spikes/esp32-pid-isolation](spikes/esp32-pid-isolation/README.md). It's throwaway C, and the real version will be Rust. The full conversation is in [docs/conversation.md](docs/conversation.md).

---

# User · 2026-12-27 02:06

Q3. The agent won't be updated over Wi-Fi. It will be update via USB by installing the firmware
Q8. Everything's okay, but don't do the C3. Do only the WROVER-E and the S3

[Request interrupted by user]

Q3. The agent won't be updated over Wi-Fi. It will be update via USB by installing the firmware
Q8. Everything's okay, but don't do the C3. Do only the WROVER-E and the S3

Yes to the rest

---

# Claude · 2026-12-27 02:09

The design is agreed, so I'm starting step 1. Your Q3 answer also simplifies the flash layout: one firmware partition, with the rest of the flash for blobs.

I'll set up the Rust build in the background. Meanwhile, I'll test what the last run left open: both cores running, and how the kernel gets control back from a workload.

---

# User · 2026-12-27 02:10

[Request interrupted by user]

<command-message>handoff</command-message>
<command-name>/handoff</command-name>
<command-args>Write an implementation plan for a new chat</command-args>

---

# Claude · 2026-12-27 02:11

I'll check where everything stands first, so the handoff describes the real state.

The implementation plan is written and ready for a new chat, but step 1 has barely started. There is only a hello-world agent project, and its first build failed.

**Build failure:** ESP-IDF couldn't download its compiler, because the Python it uses has no certificate store. A test download works with macOS's certificates, and the plan has the exact command. I haven't retried the full build.

**Correction on isolation:** last round I said a workload can't make itself privileged. The direct attempt was blocked on your board, but that claim was too strong. The ESP32 has no real user mode, so deliberately hostile code could probably still take over by abusing the CPU's loop registers. I haven't tested that. Treat isolation on the WROVER as protection against buggy workloads, not malicious ones.

---

# Claude · 2026-12-27 02:22

*(From a second copy of this chat, answering the same round 4 message and /handoff request.)*

I wrote an updated implementation plan, `k32s-handoff-2026-12-27-v2.md`, in macOS's temporary folder. It replaces the 02:15 one.

**The Rust agent now builds and boots on the WROVER-E.** It is still only a hello-world, built with ESP-IDF v6.1.1. The earlier build failure is fixed, and the fixes are in the starter project saved next to the plan.

**Missing folders:** `agent/`, `crates/`, `spikes/` and `scripts/` are gone from the project. This chat didn't delete them. The isolation test was recovered from the chat history into the temporary folder, and all 22 checks pass again on the board.

**Correction on isolation:** as noted above, the WROVER protects against buggy workloads, not deliberately hostile ones.

**Open question:** round 1 agreed on ESP-IDF 5.5.x. The plan uses 6.1.1, because it is installed, it works with the Rust crates, and the isolation results come from it.

---

# User · 2026-12-27 02:23

Use 6.1.1

---

# Claude · 2026-12-27 02:23

ESP-IDF 6.1.1 is now recorded in the plan as decided, replacing the 5.5.x from round 1. Nothing else in the plan changed. The next step is to start step 1 in a new chat.

---

# User · 2026-12-27 02:24

Save /var/folders/8z/z1btdzjx00zd_zkqf9y2kwyw0000gn/T/k32s-handoff-2026-12-27-v2.md to the current directory

---

# Claude · 2026-12-27 02:24

The plan is saved in the project as `k32s-handoff-2026-12-27-v2.md`. The starter agent and the isolation test it refers to are still only in macOS's temporary folder.


---

# User · 2026-12-27 02:24

Read k32s-handoff-2026-12-27-v2.md and continue with step 1.

---

# Claude · 2026-12-27 03:14

**Step 1 works on the board, except that some bad workloads are contained rather than killed.** Two isolated workloads run from flash on core 1. One keeps working while the other breaks 18 different rules, and Wi-Fi scans keep running on core 0.

The self-test runs 20 cases twice, and all 40 runs passed. The final code has passed it twice in a row.

| What the bad workload does | What happens |
|---|---|
| Jumps to a bad address, corrupts its stack pointer, uses a null pointer, runs an illegal instruction, divides by zero | Only that workload is killed |
| Writes to kernel memory, the MMU tables or GPIO | The write is blocked, but **the workload keeps running** |
| Loops forever | The good workload keeps its share of the CPU |
| Masks interrupts | Core 1 is reset after 8 ms, that workload ends, and the good one carries on |

**The second row falls short of the plan.** It wanted every bad action to kill the workload. The chip doesn't report blocked writes to data memory at all. For other blocked accesses it sets a flag that only a full reset clears, so the kernel can't tell who did it.

**Cost:** a system call takes 11 µs at best, and 18 to 44 µs with flash cache misses. Switching between two workloads adds about 40 µs.

**Size:** the agent is 1,025 KB with Wi-Fi and the self-test, out of 1,536 KB.

**Changes from the plan**
- Workload data starts at `0x3FA00000` instead of `0x3F800000`, so a workload can have at most 2 MB of RAM.
- FreeRTOS ticks at 1,000 Hz, because a stuck core 1 has to be caught within 20 ms.
- Workloads can't use floating-point hardware yet.

**Still true:** this protects against buggy workloads, not hostile ones.

One hang is avoided but not explained: core 1 sometimes froze when the workload interrupt code was in flash, so that code now sits in internal RAM. The hardware rules I found are in `docs/esp32-isolation.md`.

The board now runs the normal agent. To repeat the self-test:

```bash
agent/flash.sh /dev/cu.usbserial-54790253961 --selftest 75
```

Nothing is committed, since the project isn't a git repository. The C test behind the core 1 answers is only in a temporary folder that macOS may clear: `/private/tmp/claude-501/s/022464196227/scratchpad/core1`. Tell me if you want it kept in the project.

Next is step 2: the agent downloads a workload from the laptop and runs it.

---

# User · 2026-12-27 03:18

Remove ALL comments from the code

---

# Claude · 2026-12-27 03:20

All comments are gone from the code: Rust, assembly, the linker script, shell and Python scripts, and config files. No code changed.

**Checks after the removal**
- The assembly that enters and leaves a workload compiles to exactly the same machine code.
- All 40 self-test runs pass on the board, and so do the 9 loader tests.
- The board is back on the normal agent.

**What I left**
- The `#!/bin/zsh` lines, which the scripts need to run.
- The generated header in the `Cargo.lock` files, because Cargo puts it back.
- Everything in `docs/`.

**What went with them:** the usage notes at the top of the scripts, and most of the explanations in the assembly. The hardware rules behind that code are still in `docs/esp32-isolation.md`.

The project has no git history, so I kept a copy with the comments in `/private/tmp/claude-501/s/022464196227/scratchpad/with-comments`. That is a temporary folder that macOS may clear.

I'll leave comments out of new k32s code too.

---

# User · 2026-12-27 03:22

Tell me what's already done

---

# Claude · 2026-12-27 03:22

**The design and step 1 of 6 are done.** The board can run two isolated workloads from flash, and one keeps working while the other misbehaves. You can't deploy anything to it from the laptop yet.

**Working now**
- **Agent** (`agent/`): boots on the WROVER-E. The normal build only prepares core 1 and prints "k32s agent ready". Only the self-test build starts workloads and Wi-Fi.
- **Loader** (`crates/loader`): checks a workload's ELF file and plans where it goes in memory. Its 9 tests pass.
- **Sandbox** (`crates/sandbox`): runs each workload in its own address space on core 1, ends it when it crashes, and recovers core 1 if it gets stuck.
- **SDK** (`sdk/`): lets workloads log, sleep, read the uptime and exit.
- **Two test workloads** (`workloads/`): one good, one that breaks 18 different rules.
- **Self-test:** all 40 runs pass on the board, with Wi-Fi scanning at the same time.
- **Docs:** the ESP32 hardware rules are in `docs/esp32-isolation.md`, and our conversation is in `docs/conversation.md`.

**Known limits**
- A workload that writes to memory or GPIO it doesn't own is blocked, but keeps running.
- Isolation protects against buggy workloads, not hostile ones.
- Workloads can't use floating-point hardware, and get at most 2 MB of RAM each.

**Not started**
- **Step 2:** the agent downloads a workload from the laptop and runs it.
- **Step 3:** CPU and RAM limits, restarts and logs.
- **Step 4:** manifests, the scheduler and the full command-line tool.
- **Step 5:** trusted mode, and `k32s build` for existing ESP-IDF projects.
- **Step 6:** ESP32-S3 support.

There is still no git repository, so nothing is committed.
