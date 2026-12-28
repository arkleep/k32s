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
| `sdk`, `workloads` | What workloads are written with, and examples |

## Polling

A board sends its status to `POST /v1/poll` every 5 seconds, or every second while someone follows a log. The answer is the full list of workloads it should run. The board starts what is missing and stops what is no longer listed, so a lost message fixes itself on the next poll.

A board finds the server over mDNS (`_k32s._tcp.local`). After three failed polls it searches again. Workloads keep running while the server is away. The server looks for new networks every 5 seconds, so it can start before the laptop is online.

A board is Lost after 20 seconds of silence. Its workloads move to other boards 60 seconds later. A board that comes back is told to stop the ones that moved.

A workload also moves when its board has reported a problem for 60 seconds, or when its image can't fit in the board's flash. In all three cases it only moves if another board can take it. Otherwise it stays, so an outage doesn't restart workloads that kept running.

After a server restart, a board is Unknown until its first poll. It keeps its workloads but gets no new ones.

Each boot has a random ID, so the server can tell a reboot from a pause.

A board replaces a workload when anything in its description changes, not only its number. Numbers start again when the server's database is deleted.

## Images

An image is named by its SHA-256. The server sends it once, and the board keeps it in flash across reboots. After writing, the board reads the image back and compares the hash.

An image takes whole 64 KB slots, because the ESP32 maps flash in pages of that size. Images never move. When there is no gap, the board deletes images that no assigned workload uses. Each poll reports the largest gap that this could free, and the server only places a workload where its image fits in one piece.

The server keeps an uploaded image for 5 minutes, even if no workload uses it yet.

The directory exists twice, and writes alternate between the copies, so a power cut leaves at least one good copy.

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
| 0 | Wi-Fi, polling, downloads, reconciling |
| 1 | One thread for each of the 6 workload slots |

## Logs

The board keeps the last 4 KB of each workload's log until the server confirms it. The server keeps the last 1 MB.

## Flash layout

| Offset | Size | Content |
|---|---|---|
| `0x9000` | 20 KB | ESP-IDF settings and the crash counter |
| `0xE000` | 4 KB | Node settings: length, then JSON |
| `0x10000` | 1,536 KB | Agent (1,196 KB used) |
| `0x190000` | 2,496 KB | Images: 38 slots of 64 KB |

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

- Trusted mode and `k32s build`
- ESP32-S3
- Authentication between boards and server
