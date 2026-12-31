# How k32s works

| Part | Role |
|---|---|
| `crates/k32s` | Server and command line tool |
| `crates/proto` | Messages between server and boards, node settings, discovery packets |
| `crates/node` | Board logic that also runs on a laptop: limits, restarts, logs, HTTP, reconciling |
| `crates/blobstore` | Images in flash |
| `crates/loader` | Checks an ELF file before it runs |
| `crates/sandbox` | Isolation. See [esp32-isolation.md](esp32-isolation.md) |
| `agent` | The ESP32 firmware |
| `sdk`, `workloads` | What isolated workloads are written with, and examples |
| `sdk/trusted` | What `k32s build` links existing ESP-IDF projects with. See [trusted.md](trusted.md) |

## Polling

A board sends its status to `POST /v1/poll` every 5 seconds, or every second while someone follows a log. The answer is the full list of workloads it should run. The board starts what is missing and stops what is no longer listed, so a lost message fixes itself on the next poll.

A board sends a one-shot mDNS query for `_k32s._tcp.local` from an ephemeral UDP port. The server replies directly to that port. The board matches the advertised instance (PTR) to its service record (SRV) in either the answer or additional section. It uses the reply's IPv4 source address and the advertised port. After three failed polls it searches again. Workloads keep running while the server is away.

The server advertises only after its HTTP listener is ready. On macOS, Bonjour handles multicast and tracks interface changes. In testing, queries reached the Wi-Fi interface but never arrived at the server's own UDP socket. Bonjour answered them and included the SRV record in the additional section. On other platforms the server joins the multicast group directly and checks for new interfaces every 5 seconds.

A board is Lost after 20 seconds of silence. Its workloads move to other boards 60 seconds later. A board that comes back is told to stop the ones that moved.

A workload also moves when its board has reported a problem for 60 seconds, or when its image can't fit in the board's flash. In all three cases it only moves if another board can take it. Otherwise it stays, so an outage doesn't restart workloads that kept running.

After a server restart, a board is Unknown until its first poll. It keeps its workloads but gets no new ones.

Each boot has a random ID, so the server can tell a reboot from a pause.

On every poll, the server rechecks the chip, trusted opt-in and agent version for assigned workloads. It moves incompatible assignments to a compatible board or marks them Pending. A board that reports insufficient contiguous SRAM during backoff also triggers placement again.

A board replaces a workload when anything in its description changes, not only its number. Numbers start again when the server's database is deleted.

## Images

An image is named by its SHA-256. The server sends it once, and the board keeps it in flash across reboots. After writing, the board reads the image back and compares the hash.

On each deployment the agent waits for the current download, drops images that no assignment needs and closes the gaps. Replicas share one copy. Deleting a workload leaves its image cached until the next deployment.

The two layouts grow toward each other, keeping one continuous free range in the middle.

| Layout | Flash per distinct ELF | Placement | Execution |
|---|---|---|---|
| Packed | Rounded up to 4 KiB | From the end of the partition down | The sandbox copies instructions into IRAM and constants into private PSRAM. |
| Execute in place (XIP) | Rounded up to 64 KiB | From the directory up | Each trusted or XIP application gets dedicated MMU pages. |

The CLI identifies the layout from the ELF entry point. The server validates the program headers and only assigns packed images to agents that advertise support. The agent checks the actual ELF before loading it. This matters even if a packed image happens to start on a page boundary. An XIP mapping would give the workload access to the rest of that physical page.

Bit zero of the directory offset marks a packed image. The actual offset always falls on a sector boundary. Existing XIP entries have this bit clear. When a dedicated page reuses space that contained packed images, the agent erases unused sectors at the end of the page before publishing the entry.

The agent checks the layout before starting any new workload, even on a cache hit. If a running workload would move, the agent reboots and compacts after receiving assignments again, before mapping any images. Workloads already in the right place can keep running. Polls, retries and deployments with an unchanged layout cause no compaction writes.

The server keeps an uploaded image for 5 minutes, even if no workload uses it yet.

Directory updates alternate between two copies with sequence numbers and checksums. The agent copies one 4 KiB sector at a time, starting at the low end for XIP and the high end for packed images. When the destination overlaps the source, it records progress before overwriting each batch of source pages. After a power cut it can resume the move or discard the image if no longer assigned. A partially moved image stays hidden until its SHA-256 checks out.

## CPU limits

Limits are counted per 100 ms. A workload that used up its share is paused until the next 100 ms start. While it is under its request it runs at a higher priority than workloads that are over theirs.

A workload pays for:

- the time its own code ran, counted in CPU cycles between entering and leaving it
- the agent's work around that, up to 100 us each time

The second part matters. A workload that only makes system calls costs about 5 us of its own time and 40 us of the agent's per call. Without that charge it showed 110m while taking most of the core. The cap keeps a workload from paying for time when another one was running.

Measured on the board, with one workload making system calls non-stop (limit 200m), one in an endless loop (no limit), and `steady`:

| Workload | Charged |
|---|---|
| System calls, limit 200m | 199m |
| Endless loop | 551m |
| `steady` | 206m |
| All together | 957m of 1000m |

## Restarts

The first restart waits 1 second, and the wait doubles up to 5 minutes. It goes back to 1 second after 10 minutes without a failure.

If the board itself crashes three times in a row, it starts without workloads and reports `safe mode`. After a stable minute it leaves safe mode and starts them. One more crash within the next minute puts it back. A stable minute with workloads clears the count, and so does switching the power off and on or pressing reset.

## Threads

| Core | Threads |
|---|---|
| 0 | Wi-Fi, polling, downloads, flash compaction, reconciling |
| 1 | One thread for each of the 6 workload slots, the trusted app's tasks and their supervisor. Priorities are in [trusted.md](trusted.md) |

Each thread is created with its final priority. A thread that starts low and raises itself may never get to run: next to a workload that never waits, it doesn't reach the line that raises it.

### Don't use `std::sync::mpsc` in the agent

Creating a channel can corrupt the calling function's registers. The Rust compiler for ESP32 (1.100, LLVM's Xtensa backend) aligns the stack for the channel's 64-byte aligned contents by adding to the stack pointer. The processor requires the `movsp` instruction for this. When an interrupt lands in the few instructions before that addition, the caller continues with a wrong stack pointer. The agent crashed twice this way.

The same goes for any local variable with an alignment above 16 bytes. The agent uses its own `Queue`, and `cargo clippy` rejects the channels (`agent/clippy.toml`).

## Logs

The board keeps the last 4 KB of each workload's log until the server confirms it. The server keeps the last 1 MB.

## Flash layout

| Offset | Size | Content |
|---|---|---|
| `0x9000` | 20 KB | ESP-IDF settings and the crash counter |
| `0xE000` | 4 KB | Node settings: length, then JSON |
| `0x10000` | 1,536 KB | Agent (1,488 KB used, because it contains all of ESP-IDF's core libraries) |
| `0x190000` | 2,496 KB | 64 KiB for the directory and 2,432 KiB shared by both image layouts |

## Testing without Wi-Fi

This build talks to the server over the USB cable:

```bash
agent/flash.sh /dev/cu.usbserial-54790253961 --usblink --no-monitor
```

```bash
. agent/env.sh && python agent/usb-bridge.py /dev/cu.usbserial-54790253961
```

The bridge also prints the board's log. `k32s node flash` puts the Wi-Fi build back.

## Not done yet

- Rust projects in `k32s build`
- ESP32-S3 workload execution. The [bring-up probe](esp32s3.md) builds separately.
- Authentication between boards and server
