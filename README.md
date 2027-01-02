# fbshell

A small text UI for phones that run Linux on a framebuffer console, written for the Sony
Ericsson P1i ([se_p1i_linux](https://github.com/illantalex/se_p1i_linux)) but not tied to it.

- **Status bar**, always on screen: clock, Wi-Fi (network name and signal), USB network or
  cellular modem, battery (level, charging).
- **Launcher** below it: a list of entries from a config file, chosen with the arrow keys or
  a jog dial and Enter, with their digit key, or by touch.
- **Terminal view**: an entry's command (or a login shell) runs on a pseudo-terminal under
  the status bar; full-screen programs such as `htop` or `nano` work. A row of soft keys
  under it gives what a phone keypad lacks: Esc, Tab, Ctrl (for the next key), Sym, arrows
  and Home. Sym opens a table of special characters: a tap types one, or the arrow keys /
  jog dial and Enter do. Dragging scrolls back through the output (500 lines); a key returns
  to the bottom.
- **Languages** for a keypad with Latin letters: with `/etc/fbshell/keyboard.conf`
  (`examples/keyboard-p1i.conf`), a button next to Sym and Shift + Space change between English,
  German, Ukrainian and Russian. A letter key held down gives its further letters (ä, ї, ...);
  a picture of the keys is shown after a change, until the next key or tap.
- **Volume** from everywhere: Alt + Up / Down, on the P1i Alt + the jog dial, sets the connected
  Bluetooth headphones' volume, or the sound card's; also on the lock screen and with the
  display off. The status bar shows it for a moment.
- **Several programs**: a tap on the status bar (or Home) goes back to the launcher and
  leaves the program running, marked with a green dot; choosing its entry again resumes it.
  When a program exits, its entry starts it afresh.
- **Display and lock screen**: the power key switches the display off, and so does a minute
  without input (`--timeout SECONDS`, 0 for never). The power key or any key brings it back
  on a lock screen with a large clock, the date and the battery; the `*` key and then Enter
  unlock it, and it goes dark again after 10 s. Touches neither wake nor unlock the display,
  so it stays locked in a pocket. While it
  is off fbshell sleeps until input, so the phone can stay in its deepest idle state.

On the P1i's 240x320 display the terminal is 40 columns by 23 rows (6x12 font).

## Apps

Built with the SDK below, in `apps/`:

| App | What it does |
|---|---|
| `fbshell-music` | Plays the MP3s in `~/Music` and the card's `Music` folder (mpg123, with pause and position), by folders, with letters to jump to a name, and shuffle for a folder and all below it; plays on in the background and moves to the next track; volume and output: speaker, headphones, or connected Bluetooth headphones through BlueALSA, on phones that can with the sound card's equalizer |
| `fbshell-tracker` | The same for tracker modules (MOD, XM, S3M, IT), through xmp |
| `fbshell-radio` | FM tuner (`/dev/radio0`, V4L2): seek, fine tuning, signal, stereo, volume; remembers the station; records what is playing, in 48 kHz stereo (43 MB an hour as Opus), next to the sound recorder's files. Switches the card's `Audio Source` control to FM where there is one (the P1i after a handover with Symbian's FM radio playing) |
| `fbshell-recorder` | Records the microphone (`arecord`) into Opus files, or WAV files if chosen or without `libopus0`, in the card's `Recordings` folder or `~/Recordings`: time, level, the room left; plays (`aplay`), renames and deletes them; offers the sample rates the sound card has (of 8, 16 and 48 kHz). An hour takes 7, 15 or 29 MB as Opus, 58, 115 or 346 MB as WAV. `/etc/fbshell/recorder.conf` can name commands that switch the microphone on and off (`examples/recorder-p1i.conf`) |
| `fbshell-camera` | Viewfinder and photos (V4L2 cameras that give NV12, and JPEG or not; a button changes between several): autofocus, zoom, brightness, white balance, flash as strong as the distance needs, with its LED as a steady light for focusing and for things close by (not with a battery at 20% or less), the photo sizes the camera has, tall or wide photos (noted in the file, as the P1i cannot tell how it is held); shows and deletes the photos, which go into the card's `Photos` folder or `~/Photos`. Enter or the camera key takes a photo, the camera key half pressed or a tap on the viewfinder focuses. The camera is off while the app is not on the display |
| `fbshell-messages` | SMS through a cellular modem with AT commands (tested with a SIMCom A7670E on USB): conversations, sending, names for numbers, deleting. `fbshell-messages service`, started at boot, does the work, so messages come while the app is closed: it copies them from the modem to `/var/lib/fbshell/messages`, sends, and vibrates where there is a `vibrator` LED. It deletes in the modem only what is stored on the phone, and only when told to ("Free memory", or "New ones: only on the phone"), and never sends a message twice by itself. The modem's AT port is found by itself; `port = /dev/ttyUSB1` in `/etc/fbshell/messages.conf` names another one. Where the modem measures its supply (`AT+CBC`), it shows the voltage of the modem's own battery, and switches the modem off (`AT+CPOF`) after three readings below 3.4 V in a row, as nothing else may protect its cells; `switch_off = 3.5` in the same file changes that, 0 turns it off. The A7670E board tested answers about 0 V, as nothing is connected to the module's ADC pin: there is no voltage and no automatic switch-off with it. A button switches it off by hand, as its power should not be cut while it runs; a board that starts the module whenever it has power, as the tested one does, switches it on again within seconds, and the app says so |
| `fbshell-telegram` | Telegram's chats, as an app of its own, without a server in between: the login (number, code, password), the list with people, groups and channels, reading, writing, contacts. Photos and the like are named, not shown, and secret chats stay on the devices they were made with. `fbshell-telegram service`, started at boot, holds the connection, so messages come while the app is closed: it vibrates for chats that are not muted. It needs an `api_id` and `api_hash` of one's own from my.telegram.org, which the app asks for; they and the login (which is as good as the password) are in `/var/lib/fbshell/telegram`, readable by root only, the chats only in memory. A message whose sending was interrupted is never sent again by itself |
| `fbshell-flashlight` | The torch / flash LED on and off, with its brightness; off when closed |
| `fbshell-settings` | Display and keypad light, sound volume, output and equalizer, Wi-Fi (on/off, networks, password, DHCP, power save), Bluetooth headphones and speakers (on/off, volume, search, pair, connect, forget; only with `/etc/fbshell/bluetooth.conf`, `examples/bluetooth-p1i.conf`), time zone, about the phone |

## Writing apps: the SDK

An fbshell app is an ordinary terminal program; any one works (`htop`, a shell script, an
ncurses or ratatui program). While a program asks for xterm mouse reports, fbshell sends it
touches as mouse clicks and drags, so touch works with standard libraries too.

The `fbshell-sdk` crate (`sdk/`) makes such programs phone apps in a few lines:

- `ui`: a cell screen redrawn with minimal output, and immediate-mode widgets for the
  40x23 grid: buttons, on/off toggles, sliders, two-line lists with touch scrolling, text
  fields, large digits. The keypad moves the focus (arrows, jog dial), Enter activates,
  touch acts directly, Back (Ctrl-C) closes the app or goes up a page.
- `device`: the hardware through standard Linux interfaces: backlight and LEDs (sysfs), ALSA
  mixer controls, WAV and Opus recording and playing, a V4L2 FM tuner and camera, Wi-Fi
  through wpa_supplicant, the time zone.
- `picture`, `image`: pictures over the cells, such as a viewfinder, and what they are made
  of: scaled camera frames, small versions of JPEG photos.

```rust
use fbshell_sdk::ui::{App, Flow, Rect};

fn main() -> std::io::Result<()> {
    let mut count = 0;
    App::new()?.run(|f| {
        f.header("Counter");
        f.label(2, 3, &format!("Pressed {count} times"), f.theme().fg);
        if f.button(Rect::new(2, 6, 36, 3), "Press me") {
            count += 1;
        }
        Flow::Continue
    })
}
```

The closure draws the whole screen each frame and gets the frame's event (`f.event`: a key,
a touch, `Tick` with `App::tick`); widgets return what was done with them. Add a crate under
`apps/` (and to the workspace in `Cargo.toml`), build, and list it in the launcher:
`Counter = /usr/local/bin/counter`.

### Pictures

A program can put a picture over its cells: it writes the pixels into a file in `/dev/shm`
and announces it with an escape sequence, which other terminals ignore. fbshell draws it with
its own screen, so it never covers the launcher or the lock screen, and answers as soon as it
is on the display. No answer means that nobody sees the program: a camera can be switched off
then. The `picture` module does this; the sequences are described in `src/picture.rs`.

## How it works

fbshell runs on a virtual console. It switches the console to graphics mode, so the kernel
draws no text over it, and draws everything itself on `/dev/fb0` (16, 24 or 32 bits per
pixel). Keys are read from the console, so anything that types into it works: a keyboard, or
a daemon that maps a phone keypad (on the P1i, `p1ikbd`). A camera key is typed as F11 (half
pressed) and F12; it goes only to the program on screen and does not wake the display.
Such a daemon can look at `/run/fbshell-keys`, which is there while fbshell runs: the
language, and `hold` if held letters should be typed as F13 (`src/keyboard.rs`), not repeated.
Shift + Space is `ESC [ 32 ; 2 u`, Alt + Up and Down `ESC [ 1 ; 3 A` and `B`, as xterm has them.
Touches come from the first evdev device with absolute X/Y and `BTN_TOUCH`, its reported
range mapped to the screen, and only count while fbshell's console is in front. Terminal
output goes through the [vt100](https://crates.io/crates/vt100) parser; arrow keys are sent
in the application form when a program asks for it.

Where the status comes from:

| Item | Source |
|---|---|
| Clock | local time (`/etc/localtime`) |
| Battery | `/sys/class/power_supply/*` (type `Battery`); on the P1i `/run/p1i-battery` from `p1ibat` |
| Wi-Fi | a network interface with `phy80211`; name and signal from wpa_supplicant's control socket |
| Envelope | `/run/fbshell-messages` from `fbshell-messages service` and `/run/fbshell-telegram` from `fbshell-telegram service`: the number of unread messages (Telegram's muted chats do not count); red while the modem's message memory is full, as no new ones can come then |
| USB / LTE | `LTE` for an interface bound to a modem driver (`rndis_host`, `cdc_ether`, `cdc_ncm`, `cdc_mbim`, `qmi_wwan`), `USB` for `usb*` (a USB network to a PC); grey while down |

## Building

Only Docker is needed; `build.sh` builds a Rust image with the ARMv5 (armel) target and the
GNU cross linker, and builds in it as the calling user:

```sh
./build.sh          # target/armv5te-unknown-linux-gnueabi/release/: fbshell and the apps
./deploy.sh         # to root@192.168.7.2 (or the host given): /usr/local/bin, launcher.conf
```

For other phones, add the matching Rust target and linker in `docker/Dockerfile` and
`.cargo/config.toml` and run `./build.sh cargo build --release --target <target>`.

## Running

Copy the binary to the phone (e.g. `/usr/local/bin/fbshell`) and start it on a free virtual
console, switching to it:

```sh
openvt -c 2 -s -- /usr/local/bin/fbshell      # busybox openvt works too
```

`Exit` in the launcher ends it (`chvt 1` goes back to the first console). `--fb /dev/fbN`
picks another framebuffer.

The display is switched through the first backlight's `bl_power`, and the power key is the
first input device with `KEY_POWER`. While fbshell runs it writes its pid to
`/run/fbshell.pid`, so that whatever else would act on the power key leaves the display to
it (the P1i's `p1ibat` does). Without write access there, fbshell leaves the power key alone
and follows the backlight instead.

To make fbshell what the phone shows after boot, `./deploy.sh --console tty1` replaces that
console's getty in `/etc/inittab` with `fbshell-console tty1` (the old line stays, commented
out). `Exit` then leaves an auto-login shell on the console, and logging out of it starts
fbshell again.

The launcher's entries come from `$FBSHELL_LAUNCHER`, `~/.config/fbshell/launcher.conf` or
`/etc/fbshell/launcher.conf`; see `examples/launcher.conf`. Without one, it offers Terminal,
System monitor (`htop`) and Exit.

## Licence

MIT, see `LICENSE`. `vendor/` holds Lonami's grammers, a Telegram library in Rust, with small changes for
slow 32-bit phones: MIT or Apache 2.0, see `vendor/README.md`.
