# Install Punktfunk on a PS5

Punktfunk for PS5 is a folder you copy to the console. Your title loader puts it on the home
screen. This page covers installing, the first stream, updating and what to do when something
goes wrong.

> **Tested on two firmwares.** It has streamed on PS5s on system software 13.42 and 14.42. Other
> firmwares, loaders and TVs are untested, so a report from yours helps: see [When something goes wrong](#when-something-goes-wrong).

## What you need

- **A PS5 that already runs homebrew**, with a title loader that registers folders in
  `/data/homebrew` ([ShadowMountPlus](https://github.com/drakmor/ShadowMountPlus) is the common
  one) and an FTP server. Punktfunk brings no exploit and no loader.
- **A Punktfunk host** on the same network: [install it](https://docs.punktfunk.unom.io/docs/install)
  on the PC you want to stream from.
- **A computer with an FTP client**, such as FileZilla, Cyberduck or WinSCP.
- **A network cable** for the console and the host if you can. Wi-Fi works, with less headroom.

## Install

1. Download `PPSA99724.zip` from the
   [latest release](https://github.com/punktfunk/client-ps5/releases/latest). `PPSA99724.zip.sha256`
   beside it is its checksum, if you want to check the download.
2. Extract the zip. It holds the `PPSA99724` folder.
3. Connect your FTP client to the console and upload the whole `PPSA99724` folder into
   `/data/homebrew/`. The result is `/data/homebrew/PPSA99724/eboot.bin`. Don't upload the zip
   itself or only some of the files.
4. Wait for the title loader to pick it up. **Punktfunk** appears on the home screen within a
   minute. If it doesn't, restart the loader or the console.

If you have this repository, [Task](https://taskfile.dev/installation/) and Python 3, two commands
do steps 2 and 3. Set `PS5_HOST` in `.env` first (copy `.env.example`).

```sh
task unpack -- ~/Downloads/PPSA99724.zip
task deploy
```

## The first stream

1. Launch **Punktfunk**. Hosts on your network are listed by themselves. If yours is missing,
   choose **Add host** and enter its IP address. Host names don't work on the console.
2. Pick the host and pair it. Either choose **Request access** and approve the console under
   **Devices** in the host's web console, or get a PIN there from **Pair a device** and type it in.
   The [pairing guide](https://docs.punktfunk.unom.io/docs/pairing) shows the host's side.
3. Choose the desktop or a game from the host's library.

| Press | To |
| --- | --- |
| Hold the touchpad click, press Cross | Open Quick actions in a stream |
| Hold L1 + R1 + Options + touchpad click for one second | End the stream |
| Hold the touchpad click, press L3 | Send Select (Back) to the host |
| Hold the touchpad click, press R3 | Send Guide to the host |

The Create and PS buttons belong to the console and never reach the game; the last two rows stand in
for them. In the menus, the hint bar at the bottom names each button. **Settings → Input → Shortcuts**
lists all four and changes the first two. When a stream starts, a line over the picture names the
first two for six seconds.

## What works

- 3840×2160 at 60 or 120 Hz: H.264 and HEVC on the console's decoder, PyroWave on its GPU.
- HDR10 when the TV shows HDR and the host sends it. With the console's HDR on, the
  television stays in HDR for the whole session, SDR streams included.
- VRR: with VRR on in the console's settings, the TV follows the stream's pictures. Where the
  console or the TV keeps its fixed rate, the stream runs at that rate as before, and the log
  has a line that starts with `variable refresh off:`.
  [Report a problem](#report-a-problem) says how to get the log.
- DualSense rumble, haptics, adaptive triggers, light bar, touchpad and motion, one controller
  per signed-in user. The controller's speaker plays the sound a game sends it, and the menus'
  ticks.
- A USB or Bluetooth keyboard and mouse, connected to the console. They belong to the first
  signed-in user.
- Without a keyboard or mouse, from Quick actions: a keyboard that types into the host, and
  controller mouse, which moves the host's pointer with the touchpad or with the whole controller.
- Stereo, 5.1 and 7.1 sound.

HEVC at 3840×2160 and 120 Hz keeps up to about 60 Mbit/s on the console's decoder. Automatic
bitrate stays under that by itself. PyroWave needs a fast wired link.

## Update

1. Close Punktfunk on the console. A copy under a running title leaves it half-replaced.
2. Upload the new `PPSA99724` folder over the old one, as in [Install](#install).

Your paired hosts and settings are kept outside that folder, in the title's own storage, so an
update keeps them.

Keep only one copy of `PPSA99724` where your loader looks. With a second copy, on a USB drive for
example, the loader may start the older one.

## Remove

Delete `/data/homebrew/PPSA99724` over FTP, then delete Punktfunk from the home screen as you
delete any title. To forget the console on a host, remove it under **Devices** in the host's web
console.

## When something goes wrong

### Punktfunk does not appear on the home screen

Check that `/data/homebrew/PPSA99724/eboot.bin` and `/data/homebrew/PPSA99724/sce_sys/param.json`
exist. Then restart your title loader and wait a minute.

### An old version starts after an update

The loader found a second copy of `PPSA99724`. Delete the extra one and restart the loader.

### My host is not listed

Choose **Add host** and enter the host's IP address. Check that the console and the host are on
the same network.

### The picture is 1080p on a 4K display

Some displays show 3840×2160 only at 60 Hz. Punktfunk asks the console for 120 Hz, and the
console then drops such a display to 1920×1080. For 3840×2160 at 60 Hz, turn off **Enable 120 Hz
Output** under the console's **Settings → Screen and Video → Video Output**, then start
Punktfunk again.

### The picture stutters

Use a cable for the console and the host. Under **Settings**, leave the bitrate on Automatic.

### Report a problem

[Open an issue](https://github.com/punktfunk/client-ps5/issues) or ask on
[Discord](https://discord.gg/wzEGg9y45z). Say what you did and when, and add:

- the console's firmware, your title loader and its version
- the TV and whether the console is on a cable or Wi-Fi
- Punktfunk's version on the console (**Settings → About**) and on the host
- the console's log: on the host's card, choose **Send logs to host**, then download it from the
  **Logs** page of the host's web console. Read it before you share it: it names your hosts and
  their addresses.

[`tester.md`](tester.md) has the scripted test runs the developer may ask for.
