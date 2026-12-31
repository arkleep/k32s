# Using k32s

The laptop runs the server. Each board joins the same Wi-Fi network, finds the server and asks it what to run.

## Start the server

```bash
cargo run --release -p k32s -- server
```

It listens on port 6532 and keeps its data in `~/.k32s`. There is no authentication, so anyone on the network can deploy workloads. Use a network you trust.

## Set up a board

1. Copy `node.example.toml` to `node.toml` and fill in the network name and password. Git ignores `node.toml`.
2. Connect the board over USB and run:

```bash
cargo run --release -p k32s -- node flash
```

The board needs a 2.4 GHz network. It must be the network the laptop is on, without client isolation (guest networks often have it).

| Setting in `node.toml` | Meaning |
|---|---|
| `ssid` | Network name |
| `password` | Network password, empty for an open network |
| `server` | Optional `ip:port`, used when the board can't find the server by itself |
| `allow_trusted` | Optional. `true` lets the board run [trusted apps](trusted.md), which aren't isolated |

The settings are stored unencrypted in the board's flash.

For automatic discovery, leave `server` out of `node.toml`. On macOS, look for `Bonjour registered _k32s._tcp.local` in the server log. The board's serial log at 115200 baud shows `found k32s via mDNS` followed by `connected to`. If it uses a configured fallback, the log says so.

When upgrading from a version that only read the mDNS answer section, update both the server and the agent. Older agents miss the port in Bonjour's additional records. Flashing the agent replaces the board's settings with those in `node.toml`, so check `allow_trusted` before flashing.

After a reset the router may refuse the board once, because it still remembers the old connection. The board tries again after 2 seconds and is usually back within about 10.

## Run workloads

```bash
cd workloads && cargo build --release
```

```bash
cargo run --release -p k32s -- apply -f workloads/blinky.yaml
```

| Command | What it does |
|---|---|
| `k32s get workloads` | State, restarts, CPU use, and why something isn't running |
| `k32s get nodes` | Boards, what is reserved on them, and when they last reported |
| `k32s describe <name>` | One workload or node in detail |
| `k32s logs <name> [-f]` | Its log, optionally following |
| `k32s delete <name>` | Stop and remove it |
| `k32s build <project>` | Build an existing ESP-IDF project as a [trusted app](trusted.md) |
| `k32s node forget <name>` | Remove a board that is gone for good |

Boards ask for changes every 5 seconds, so a new workload takes about 5 to 10 seconds to show as running.

## Choosing a flash layout

The default isolated workload linker script, [esp32.x](../sdk/esp32.x), packs ELFs in 4 KiB sectors. Update the CLI, server and board agent together, then rebuild and apply workloads to use it. The CLI detects the layout from the ELF. There is no manifest switch.

The packed layout allows **6,912 bytes of instructions and literal pools**. The ELF can be much larger. Constants, initialized data, BSS and the stack must fit in `limits.memory`. A program with a large constant table may need a higher limit. The agent also keeps a private 6,912-byte code buffer per running instance.

For larger code or large read-only tables, change the workload project's linker argument in `.cargo/config.toml` from `-T../sdk/esp32.x` to `-T../sdk/esp32-xip.x` and rebuild. This keeps code and constants in flash with dedicated 64 KiB pages. Existing execute-in-place binaries remain supported. Trusted apps always use dedicated pages.

## Manifest

```yaml
kind: Service
name: blinky
image: target/xtensa-esp32-none-elf/release/blinky
replicas: 1
restart: Always
resources:
  requests: { cpu: 10m }
  limits: { cpu: 100m, memory: 32Ki }
grants:
  gpio: [12]
arg: 12
```

| Field | Meaning |
|---|---|
| `kind` | `Service` runs forever, `Job` runs until it exits with code 0 |
| `image` | ELF file, relative to the manifest |
| `mode` | `untrusted` (default, isolated) or `trusted`. See [trusted.md](trusted.md) |
| `restart` | `Always`, `OnFailure` or `Never`. Default: `Always` for a Service, `OnFailure` for a Job |
| `requests.cpu` | Guaranteed share of the core, in thousandths |
| `limits.cpu` | Most it can use. Default: the whole core |
| `limits.memory` | RAM, in steps of 32 KB up to 2 MB. Default: 64 KB |
| `limits.sram` | Internal RAM, only for trusted apps |
| `grants.gpio` | Pins it may use. No two workloads on a board can share a pin |
| `arg` | A number the workload reads with `k32s_sdk::arg()` |

## Pins on the LILYGO T-SIM7000G

| Pin | Connected to |
|---|---|
| 12 | Blue LED, on when the pin is low. Must be low or unconnected at reset, or the board won't start |
| 2, 13, 14, 15 | SD card |
| 4, 5, 25, 26, 27 | SIM7000G modem: power key, reset, DTR, RX, TX |
| 35, 36 | Battery and solar voltage |
| 18, 19, 21, 22, 23, 32, 33 | Free |
