# Trusted mode: running existing ESP-IDF apps

A trusted workload is a normal ESP-IDF project. It keeps its `app_main`, its tasks, its drivers and its components. `k32s build` rebuilds it so that it runs next to the agent instead of owning the whole board.

There is **no isolation**. A trusted app can read and overwrite anything on the board, including the Wi-Fi password. A crash reboots the board. Only CPU and memory are limited. Use it for code you trust, and the normal mode for everything else.

## How to use it

1. Add `allow_trusted = true` to `node.toml` and run `k32s node flash`. Boards refuse trusted apps without it.
2. Build the project. It has to use the same ESP-IDF version as the agent:

```bash
k32s build path/to/project
```

3. Apply a manifest that points at the result:

```yaml
kind: Service
name: my-app
mode: trusted
image: path/to/project/build-k32s/my-app.elf
resources:
  requests: { cpu: 200m }
  limits: { cpu: 500m, memory: 512Ki, sram: 48Ki }
```

| Field | Meaning in trusted mode |
|---|---|
| `limits.memory` | PSRAM for static data and `malloc`, in steps of 32 KB up to 1,984 KB. Default: 256 KB |
| `limits.sram` | Internal RAM for task stacks, DMA buffers and `MALLOC_CAP_INTERNAL`, in steps of 8 KB up to 128 KB. Default: 32 KB |
| `limits.cpu`, `requests.cpu` | As for other workloads, for all of the app's tasks together |
| `grants` | Not needed. The app can use every pin |

An app only runs on the exact agent it was built against. After `k32s node flash` installs a changed agent, build the app again. The server and the board both check this.

## What works

These examples from ESP-IDF 6.1.1 ran on the ESP32-WROVER-E without changes to their code:

| Area | Examples |
|---|---|
| Basics | `hello_world`, `blink`, `generic_gpio` |
| Peripherals | `ledc_basic` (PWM), `spi_master/lcd` (with no display connected) |
| Storage | `nvs_rw_value` |
| FreeRTOS and C++ | `basic_freertos_smp_usage`, `cxx/pthread` |
| Console | `system/console/basic` (output only, see below) |
| Network | `wifi/getting_started/station`, `sockets/tcp_client` |

## What is different from a board of its own

- **One trusted app per board**, next to up to six isolated workloads.
- **Stopping, replacing, restarting or completing a trusted Job reboots the board.** This takes about 6 seconds, and the isolated workloads restart too.
- **All tasks run on core 1**, whatever core they ask for. A task that never waits blocks every task of the app with a lower priority. On two free cores that can go unnoticed.
- **Wi-Fi belongs to the agent.** Calls that set up Wi-Fi succeed without doing anything, and the app receives the usual "connected" and "got IP" events. Its own network name and password are ignored. It can't open an access point.
- **Project settings are mostly ignored.** The app uses the agent's ESP-IDF, so only the main task's stack size, the log level and the project's own options are taken over. `k32s build` lists the settings that it ignored.
- **The clock doesn't start at zero.** `esp_timer_get_time()` counts from the board's start, so the app begins several seconds in. The `esp_timer` example fails because of this: it schedules something for 3 seconds after power-on.
- **Standard output goes to the k32s log.** Standard input isn't connected.
- **C++ exceptions are off**, as they are by default in ESP-IDF.
- **Interrupt handlers don't run while flash is being written**, even those that ask for it.
- **Bluetooth and sleep modes aren't supported.** Nothing stops an app from entering deep sleep, which takes the board offline.
- **Code in `esp_timer`, FreeRTOS timer and event callbacks isn't limited**, because it runs in the agent's tasks.

## Stopping cleanly

An app may define this function:

```c
void k32s_stop(void);
```

It is called when the app should stop. The board reboots when all of the app's tasks have ended, or after 10 seconds. Without the function the board reboots at once.

Functions registered with `esp_register_shutdown_handler()` run before the reboot, for 3 seconds at most. If the board cannot start the fallback timer task, it reboots immediately.

A Job is finished when `app_main` has returned and all of the app's tasks have ended. The board saves the result and reboots before it can reclaim the image. This keeps registered callbacks valid during shutdown. Calling `esp_restart()` counts as exiting with code 0. Failure to create the main task or its supervisor counts as a failed run and follows the restart policy.

## When it crashes

The reason and the last 2 KB of the log are kept in memory that survives the reboot. The board reports them before it starts the app again:

```
crash-0  Service  esp32-9c6c9c  Backoff  1  0m  crashed: StoreProhibited at 0x403001e5, in task main
```

To find the line of code, run this in the project:

```bash
xtensa-esp32-elf-addr2line -pfiaC -e build-k32s/app.debug.elf 0x403001e5
```

The board attributes a panic to the app when the faulting task belongs to it or the program counter is inside its code. These crashes and crashes during a requested stop are exempt from safe mode. An unattributed watchdog reset counts as a board failure. The board restores a result only when the complete trusted workload description matches.

## How it works

### Linking

A second copy of ESP-IDF wouldn't fit, and two copies would fight over the hardware. So the app is linked against the agent that is on the board:

1. The agent contains the whole of ESP-IDF's core libraries (`sdk/trusted/core.txt`), not only what it uses itself.
2. `k32s build` configures and compiles the project with ESP-IDF, then does its own final link. Every function that the agent has is taken from there, and only missing ones are added to the app. `hello_world` becomes 2 KB.
3. The agent's ID, the first 8 bytes of its SHA-256, is written into the app.

`k32s node flash` keeps the agent that it flashed in `agent/target/flashed/`, and `k32s build` links against that copy.

### Memory

| Address | Content | Most |
|---|---|---|
| `0x3F700000` | Constants, in flash | 1 MB |
| `0x40300000` | Code, in flash | 1 MB |
| `0x3FA10000` | Data and heap, in PSRAM | 1,984 KB |

`malloc` and its relatives are redirected (`sdk/trusted/wrapped.txt`). Memory that the app asks for comes from its own two areas, and memory that the agent asks for doesn't, even inside the same call.

App requests for executable, IRAM byte-accessible or RTC memory fail. The board reports its largest contiguous internal DMA block after reserving space for the supervisor and quota task. The scheduler checks this value during placement and again after a failed start.

Each task has 128 bytes of thread-local storage, including the 4-byte ownership word. This leaves 124 bytes for app variables. The ownership word tells the allocator whether to charge the app or the agent.

### CPU

A supervisor on core 1 adds up the run time of the app's tasks every 5 ms. At the limit it pauses them until the next 100 ms start, but only tasks that hold no mutex. While the budget is exhausted, a higher-priority task waits for interrupts above the app's ordinary priorities. This preserves blocked waits and prevents newly ready tasks from running between samples. A mutex holder can keep running until the next sample after it releases its last mutex. The app's guaranteed share is given out in pieces of about 5 ms, so other workloads aren't blocked for long.

| Priority on core 1 | Thread |
|---|---|
| 22 | Supervisor |
| 13-21 | Trusted app, while it is owed part of its request |
| 12 | Isolated workloads within their request |
| 11 | Isolated workloads over their request |
| 10 | Quota task while the trusted app is paused |
| 1-9 | Trusted app over its request |

The app can use up to nine distinct task priorities at once. Creating a task at a tenth distinct priority fails. Changing an existing task to a tenth distinct priority leaves it unchanged and writes a warning. The app's tasks keep their relative order, and `uxTaskPriorityGet` returns the accepted priority.

Measured with an app that never waits, next to `steady`:

| App | App gets | `steady` gets |
|---|---|---|
| Request 100m, limit 250m | 251m | 191m |
| Request 500m, no limit | 710m | 201m |

### A bug in ESP-IDF that the agent works around

`pthread_once` in ESP-IDF 6.1.1 doesn't wait when another thread is still running the initialization. Two C++ threads that use a stream for the first time at the same moment then crash. The agent replaces it with a version that waits.
