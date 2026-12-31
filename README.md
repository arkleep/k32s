# k32s

k32s runs native workloads on ESP32 boards. Flash each board over USB once, then deploy and update workloads over Wi-Fi.

## Quick start

Deploy [`steady`](workloads/steady/src/main.rs) to check memory and CPU registers on the board. It prints a progress line every 50 rounds and needs no external wiring.

**Anyone who can reach the server can deploy code.** The server uses plain HTTP without authentication. Run it on a network you trust.

### 1. Build the server and workloads

The test board is an ESP32-WROVER-E with 8 MB of PSRAM. The [partition table](agent/partitions.csv) assumes 4 MB of flash. The ESP32-S3 has a [standalone hardware probe](docs/esp32s3.md) and cannot yet run cluster workloads.

The scripts use Zsh on macOS. Build the server and command-line tool with stable Rust and Cargo. For the board, install the `esp` Xtensa Rust toolchain, `ldproxy`, and ESP-IDF 6.1.1 with its Python tools.

Check the paths in [`agent/env.sh`](agent/env.sh). The script expects `~/export-esp.sh` and an ESP-IDF installation under `~/.espressif/`.

Run these commands at the repository root. The subshell selects the workload toolchain.

```sh
cargo build --locked --release -p k32s
(cd workloads && . ../agent/env.sh && cargo build --locked --release)
```

### 2. Start the server

Leave the server running in the first terminal.

```sh
./target/release/k32s server
```

The server listens on TCP port `6532` and stores its data in `~/.k32s`. Use `server --port` to change the port or `server --data` to choose another directory.

### 3. Connect a board

The board needs 2.4 GHz Wi-Fi. Use the same local network as your laptop, with multicast enabled and client isolation disabled.

In a second terminal at the repository root, add `k32s` to your path. Copy the example configuration with `cp -n` to preserve any existing `node.toml`.

```sh
export PATH="$PWD/target/release:$PATH"
cp -n node.example.toml node.toml
```

Enter your Wi-Fi credentials in `node.toml`. Omit `server` to let the board find the server by mDNS.

```toml
ssid = "my-network"
password = "my-password"
allow_trusted = false
```

Git ignores `node.toml`. The board stores the credentials in flash without encryption.

**Back up the board before flashing.** The flash command replaces the bootloader, partition table, firmware, and node settings.

Connect the board over USB. If you have several boards connected, select one with `k32s node flash --port <device>`.

```sh
k32s node flash
k32s get nodes
```

Give the board a few seconds to join Wi-Fi. Repeat `k32s get nodes` until the board reports `Ready`.

### 4. Deploy the service

The [`steady` manifest](workloads/steady.yaml) requests 30% of one core and caps CPU use at 50%. It allocates 64 KiB of memory. The image path is relative to the manifest.

```yaml
kind: Service
name: steady
image: target/xtensa-esp32-none-elf/release/steady
resources:
  requests: { cpu: 300m }
  limits: { cpu: 500m, memory: 64Ki }
```

```sh
k32s apply -f workloads/steady.yaml
k32s get workloads
```

The board polls every five seconds by default. When `steady-0` shows `Running`, follow its log.

```sh
k32s logs steady -f
```

Look for lines like `round 50 at 12345 ms`. Press Ctrl+C to stop following the log. The service keeps running.

Edit the manifest and apply it again to update the service. Inspect the result with `describe`. When you're done, `delete` stops and removes the service.

```sh
k32s describe steady
k32s delete steady
```

## What runs on a board

By default, the agent restarts a `Service` whenever it exits. A `Job` runs to completion. The agent retries it only if it fails.

| | Isolated workloads | Trusted applications |
|---|---|---|
| Manifest mode | `untrusted` by default | `trusted` requires `allow_trusted = true` on the board |
| Build | Write `no_std` Rust with the [k32s SDK](sdk/src/lib.rs). | Rebuild an existing ESP-IDF project with `k32s build`. |
| Access | Workloads use system calls and the GPIO pins you grant. | Applications have full access to the board, including Wi-Fi credentials. |
| Capacity | Up to six per board | One per board alongside the isolated workloads |
| Crash recovery | The agent can restart the affected workload on its own. | A crash reboots the board and interrupts every workload. |

New isolated builds use 4 KiB flash sectors. Programs with more than 6,912 bytes of code and literals can use the [execute-in-place linker script](docs/usage.md#choosing-a-flash-layout). Trusted applications and existing execute-in-place images retain dedicated 64 KiB pages.

The sandbox limits the damage a bug can cause. It cannot safely contain hostile code. Leave trusted mode disabled unless you control the applications on the board.

## How a deployment works

`k32s apply` reads a YAML manifest and sends the workload description and ELF executable to a Rust server on your laptop. The server stores cluster state in SQLite. It selects a board with enough CPU time, memory, flash space, and free GPIO pins.

The agent on each board uses multicast DNS (mDNS) to find the server. Each HTTP poll sends status, CPU use, and logs to the server. The server replies with the board's assignments. The agent downloads missing executables and starts the assigned workloads. They keep running if the laptop goes offline.

```mermaid
sequenceDiagram
    participant CLI as k32s CLI
    participant Server as k32s server
    participant DNS as mDNS responder
    participant Board as ESP32 agent

    Server->>DNS: Advertise _k32s._tcp.local. on port 6532
    Board->>DNS: Query _k32s._tcp.local. over multicast
    DNS-->>Board: Reply directly with the service port
    Board->>Server: POST /v1/poll with board capacity
    Server-->>Board: No workloads assigned

    CLI->>Server: POST /v1/images with the steady executable
    Server-->>CLI: Image digest
    CLI->>Server: POST /v1/workloads with the service description
    Server->>Server: Assign steady-0 to the board
    Server-->>CLI: Created

    Board->>Server: POST /v1/poll with board status
    Server-->>Board: Run steady-0
    opt Image missing from flash
        Board->>Server: GET /v1/images/{digest}
        Server-->>Board: ELF executable
        Board->>Board: Write to flash and verify the digest
    end
    Board->>Board: Start steady-0

    loop Every five seconds by default
        Board->>Server: POST /v1/poll with status, CPU use and logs
        Server-->>Board: Current assignments and next poll interval
    end
```

## Discovery and troubleshooting

The board queries `_k32s._tcp.local.` over UDP at `224.0.0.251:5353`. It connects to the reply's IPv4 source address on the advertised TCP port. After three failed polls in a row, the board repeats the query. This lets it find the laptop again if its IP address changes.

| Symptom | What to check |
|---|---|
| No board appears in `k32s get nodes` | Read the serial log at 115200 baud. Check for Wi-Fi errors, then look for `found k32s via mDNS` and `connected to`. |
| Discovery times out | On macOS, look for `Bonjour registered _k32s._tcp.local` in the server log. Check that the network allows multicast and the firewall allows connections to the server. |
| The command-line tool can't reach the server | It connects to `127.0.0.1:6532` by default. For a remote server, set `K32S_SERVER` or pass `--server host:port`. |
| A workload stays `Pending` | Read the reason in `k32s get workloads`. Run `k32s describe <node>` to check the board's assignments and firmware ID. |

If your network blocks multicast, add a fallback address such as `server = "192.168.1.10:6532"` to `node.toml` and flash the board again. The board tries mDNS first.

## Development

Run the host tests with stable Rust. The two-board simulation needs local loopback sockets.

```sh
cargo test --locked --workspace
```

The agent and workloads have separate Cargo workspaces. This command builds the agent without flashing a board.

```sh
(cd agent && . ./env.sh && cargo build --locked --release)
```

## Further reading

- [Using k32s](docs/usage.md) covers manifests, GPIO pins, and the LED example.
- [Trusted mode](docs/trusted.md) explains how to rebuild an ESP-IDF project against the exact agent on a board.
- [Architecture](docs/design.md) describes scheduling, polling, flash storage, CPU accounting, and recovery.
- [ESP32 isolation](docs/esp32-isolation.md) documents hardware tests, failure modes, and known limits.
