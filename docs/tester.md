# Testing Punktfunk on a PS5

To install and use Punktfunk, read [`install.md`](install.md). This page is for test rounds with
the developer: it takes you from a fresh clone to the logs the developer needs. You run a few
tasks on your computer; the developer reads what they bring back. A failure with its log is a
good result.

## What you need

- **The console:** a PS5 that runs homebrew (13.42 and 14.42 are proven; 13.60 is what the sources
  describe), with an FTP server on port 2121
  and a title loader that launches folders in `/data/homebrew`. A klog server on port 3232 is
  optional and helps with crashes.
- **A computer** on the same network with [Python 3](https://www.python.org/downloads/),
  [Task](https://taskfile.dev/installation/) and this repository. The live log and `task klog`
  need `nc`, which macOS and Linux have.
- **A Punktfunk host** on the same network ([install it](https://docs.punktfunk.unom.io/docs/install))
  and its IP address. Use a cable for the console and the host in the stream rounds.
- **The build:** a release's `PPSA99724.zip`, which holds **Punktfunk**, or `title.zip` from
  the developer, which also holds **Punktfunk Probe** (PPSA99725).

## Set up once

1. Clone this repository and open a terminal in it.
2. Copy `.env.example` to `.env` and set `PS5_HOST` to the console's IP address. Leave the title
   ids as they are.
3. Unpack the build. Do this again with every new build:

   ```sh
   task unpack -- ~/Downloads/title.zip
   ```

> **Close a title before you deploy it.** Closed means gone from the home screen, including any
> crash dialog: close the dialog first. A deploy under a running title leaves it half-replaced.

## Round 1: the probe

The probe checks what the client needs from the console, one line per check, then closes
itself. It runs twice: the second launch checks that its files and its pairing survived.

1. Upload it. A new title takes up to 45 seconds to appear on the home screen.

   ```sh
   task probe-deploy
   ```

2. In the host's web console, open **Devices**, click **Pair a device** and **Show PIN**. The PIN
   lasts two minutes.
3. Name the host and the PIN:

   ```sh
   task probe-host -- 192.168.1.20 1234
   ```

4. Launch **Punktfunk Probe** from the home screen and leave it alone until it closes. Near the
   end it shows four colour fills for half a minute, then a grey picture for about a minute
   while the television changes mode several times. During the grey picture, note when the
   television shows its HDR badge and what refresh rate its information bar reads. Hold the
   controller for the next check: it buzzes on one side, then the other, then rumbles. Note
   which side came first. The last check measures the video decoder for about two minutes.
5. Fetch its log. It prints one line: `ok: …`, `FAILED (…): …` or `STOPPED in …`.

   ```sh
   task probe-fetch
   ```

6. Launch **Punktfunk Probe** again, wait until it closes, and run `task probe-fetch` again.

Send both printed lines and the files in `bundles/PPSA99725/`. With this first report, also
tell the developer your console model, firmware, title loader and its version, the display and
its highest refresh rate, and whether the console is on a cable or Wi-Fi.

## Round 2: the menu

1. Upload the client and queue the menu scenario:

   ```sh
   task deploy
   task test-run -- menu
   ```

2. Launch **Punktfunk** and leave the controller alone. It draws its menu, saves pictures of it
   and closes itself.
3. Fetch the result. Send the line it prints and the folder it names.

   ```sh
   task fetch-bundle
   ```

## Round 3: pair and stream

1. Launch **Punktfunk**. If your host is not listed, choose **Add host** and enter its IP
   address. Host names don't work on the console.
2. Pick the host and pair it. Either choose **Request access** and click
   **Approve** under **Devices** in the host's web console, or type a PIN from **Pair a device**
   into **PIN** and choose **Pair**. The [pairing guide](https://docs.punktfunk.unom.io/docs/pairing)
   shows the host's side.
3. Go back to the home screen and choose **Quit**. The hint bar names the button.
4. Queue a stream to your host for 60 seconds, launch **Punktfunk** and leave the controller
   alone until it closes:

   ```sh
   task test-run -- stream 192.168.1.20 60
   ```

5. Run `task fetch-bundle` and send the line and the folder.

## Round 4: bitrate, VRR, triggers, pointer

Five short tests. Each stands alone: run the ones your setup allows. Tests B to E need the
host paired first (Round 3, steps 1 to 3). With every report, name the host's version and
graphics card, and say whether the console is on a cable or Wi-Fi.

### A. Decoder benchmark (no host needed, 3 minutes)

```sh
task probe-deploy
task probe-bench
```

Launch **Punktfunk Probe** and wait until it closes, about two minutes. Then:

```sh
task probe-fetch
```

Send the `vd2-bench:` lines it prints. `task probe-host` turns the full probe back on.

### B. A stream at a high fixed bitrate

1. In **Punktfunk**, open **Settings**, set **Video codec** to HEVC and **Bitrate** to
   150 Mbit/s, then choose **Quit**.
2. Run a 60 second stream on a busy game scene and fetch it, with your host's address in
   place of `192.168.1.20`:

   ```sh
   TELEMETRY_LEVEL=debug task deploy
   task test-run -- stream 192.168.1.20 60
   task fetch-bundle
   ```

3. Do it again at 250 Mbit/s. Send both folders and say whether the picture stuttered or fell
   behind.

### C. VRR

Start the live log first (see **Playing**, below).

1. Turn VRR on in the console's settings. Stream a game held at 60 frames a second for two
   minutes, then one at about 45. End the stream.
2. Turn VRR off and stream for a minute.
3. Send `live.log`, what the television's refresh readout showed in each case, and any
   tearing, flicker or black flash, with when it happened.

### D. Triggers and light bar

Start the live log first. On the host, play a game that drives a DualSense's adaptive
triggers.

1. Switch between a few weapons or tools, then quit the game to the desktop.
2. Each trigger effect should change or clear, with nothing left on the trigger afterwards. The
   light bar should follow the game.
3. Send `live.log`, the game's name, and what felt wrong and when.

Host 0.49.0 can lose a trigger effect while a game animates the light bar. The next host build
fixes that.

### E. Touchpad pointer

1. Stream the host's desktop. Open Quick actions, choose **Controller mouse**, then **Touchpad**.
2. Move one finger slowly onto a small target, such as a window's close button. Then swipe fast
   across the pad.
3. Say whether a slow finger points finely enough, whether a fast swipe still crosses the
   screen, and what felt too slow or too fast.

### F. SDR output, controller lights and the mute button (no host needed, 3 minutes)

Turn HDR on in the console's settings and use a television that shows HDR.

```sh
task probe-deploy
task probe-only -- output-mode mute-button player-lights raw-report
```

Launch **Punktfunk Probe** and hold the controller. In this order:

1. A grey picture for up to 80 seconds. The television may go black for a moment several times.
   Note when its HDR badge goes off or comes back.
2. The light bar turns blue for 8 seconds, then green for 8. Press the mute button twice in each.
3. The five player lights under the touchpad may step through players 1 to 4, a second each.
4. For six seconds the outer and middle player lights and the mute button's light may turn on.

Run `task probe-fetch` and send its last line, the log, and what lit up.

## Playing

After a stream round passes, play as you would on any client.

| Press | To |
| --- | --- |
| Hold the touchpad click, press Cross | Open Quick actions in a stream |
| Hold L1 + R1 + Options + touchpad click for one second | End the stream |
| Hold the touchpad click, press L3 | Send Select (Back) to the host |
| Hold the touchpad click, press R3 | Send Guide to the host |

The Create and PS buttons belong to the console and never reach the game; the last two rows stand in
for them.

When something goes wrong, note the time and what you did. A live log tells the developer the
rest. Before launching, start a listener on your computer, then deploy with your computer's IP
address:

```sh
nc -lk 9999 | tee live.log
TELEMETRY=192.168.1.10:9999 task deploy
```

Send `live.log`. A plain `task deploy` turns the live log off again.

## Troubleshooting

### `Couldn't reach the console at …`

The console's FTP server is not running, or `PS5_HOST` is wrong. Start the FTP server and check
the address in `.env`.

### The title does not appear on the home screen

A new title takes up to 45 seconds. If it is still missing, start your title loader and wait
again.

### The home screen shows no background, or the old one

ShadowMountPlus copies a title's pictures to `/user/appmeta/PPSA99724/` when it first registers the
title. A later deploy replaces them in `/data/homebrew` only. Upload `pic0.dds` and `pic1.dds` from
`dist/PPSA99724/sce_sys/` to `/user/appmeta/PPSA99724/` over FTP, then restart the console.

Don't delete Punktfunk from the home screen for this. The console may delete its paired hosts and
settings with it.

### `No bundle on the console yet` or `No probe.log on the console yet`

The title did not finish its run. Queue the run again, launch, and wait for the title to close by
itself. If it crashes, run `task klog > klog.txt` in a second terminal before the next launch and
send `klog.txt`.

### `STOPPED in check …`

The probe ended inside that check, usually by crashing. Close the crash dialog, then send the log
with a `task klog` capture of the same launch.

### The PIN is refused

It lasts two minutes. Show a new one, run `task probe-host` again with it, then launch.
