<div align="center">

<img src="packaging/hoot.svg" width="112" alt="">

# Hoot

**AirDrop for Linux, in a window.** Send files to nearby iPhones, iPads and Macs, and receive theirs.
Nothing to install on the phone, no account, no cloud.

<img src="docs/screens.png" width="880" alt="Four screens of Hoot: ready to receive, several transfers at once, sending to three devices, and the list of files to send">

</div>

## What it does

- **Ready when it opens.** The radio starts by itself and your computer is visible for 10 minutes. Choose Off,
  1 hour or Always instead.
- **Many transfers at once.** Send to several devices together, each with its own progress ring, while others send
  to you.
- **Asks first.** Nothing is saved until you accept it. A request says who it's from, what it is and how big.
- **A file list you can change.** Add, remove or open files before and between sends.
- **Works without a Wi-Fi network**, on cards that allow it ([see below](#without-a-wi-fi-network)).

> [!NOTE]
> Hoot is new, and has only been used with a real iPhone on one laptop and Wi-Fi card. It isn't made by, affiliated
> with or endorsed by Apple. AirDrop, iPhone, iPad and Mac are trademarks of Apple Inc.

## Will it work on my computer?

It depends on the Wi-Fi card. Hoot uses [Owly](https://github.com/t4t5/owly) for the radio, so check
[Owly's list of cards](https://github.com/t4t5/owly#supported-hardware), or install Owly and run `owly doctor`.

| | |
|---|---|
| Tested on | Realtek RTL8852BE (`rtw89_8852be`), CachyOS, kernel 7.3.9, Hyprland |
| System | Linux on x86-64, NetworkManager, BlueZ, a Vulkan driver |
| Wi-Fi | While you're connected, your network has to be on channel 6, 44 or 149 |

## Install

There are no packages yet, so you build it. These steps are for Arch and its relatives.

1. Install what it needs. `owly` is in the AUR.

   ```sh
   sudo pacman -S --needed rust clang git curl python zenity xdg-utils xdg-user-dirs libnotify \
       wayland libxcb libxkbcommon freetype2 harfbuzz fontconfig vulkan-icd-loader
   paru -S owly
   ```

2. Install [Blood](https://github.com/anomalyco/blood) 0.0.22, the language the window is written in.

   ```sh
   curl -fsSLO https://github.com/anomalyco/blood/raw/v0.0.22/tools/install/install.sh
   sh install.sh --version 0.0.22
   ```

3. Build and install Hoot, for your user only.

   ```sh
   git clone https://github.com/7HR4IZ3/hoot && cd hoot
   ./setup.sh      # wgpu-native, in ~/.local
   ./build.sh
   ./install.sh
   ```

4. If you have a firewall, let AirDrop in. For `ufw`:

   ```sh
   sudo ufw allow in on awdl0 from fe80::/10 to any port 8771 proto tcp
   ```

Hoot is now in your launcher, or run `hoot`. `hoot photo.jpg` opens it with a file ready to send.
`./install.sh --remove` uninstalls it.

## Use it

**To receive**, open Hoot, then share from the phone and pick your computer. Files go to your Downloads folder.

**To send**, press **Send files**, choose some, and click a device. Click it again to stop. On the iPhone, AirDrop has
to be on **Everyone for 10 Minutes**, with the screen on.

<details>
<summary><b>The phone and the computer don't see each other</b></summary>

- Set AirDrop to **Everyone for 10 Minutes** again: it runs out.
- Run `owly doctor`. It says what's in the way, such as a Wi-Fi channel AirDrop doesn't use.
- Check the firewall rule above.
- Restart the iPhone. Sometimes it stops answering until then.

</details>

<details>
<summary><b>Open it as a floating window in Hyprland</b></summary>

With a Lua configuration:

```lua
hl.window_rule({ match = { class = "^(hoot)$" }, float = true, center = true, size = { 440, 740 } })
```

</details>

### Without a Wi-Fi network

AirDrop needs the Wi-Fi card, not a network. The `owly` package's radio service refuses to run while disconnected on
cards that normally share their connection. The one in this repository can hold a channel by itself instead, so far
only on the RTL8852BE:

```sh
sudo ./install-radio.sh build/owlyd US    # your country's code
```

This installs `hostapd` if it's missing (with `pacman`), runs the service from `/usr/local/lib/hoot` in place of the
package's, and writes your country to `/etc/owly/radio.toml`, since it decides which channels are allowed.
`sudo ./install-radio.sh --remove` goes back.

Leave Wi-Fi switched on, but disconnected. You can't join a network until Hoot is hidden or closed.

### Speed

Measured on one laptop with an RTL8852BE, channel 149, not connected to any network:

| | Speed | Transfer |
|---|---|---|
| Receiving | about 23 MB/s | a 186 MB video in 8 seconds |
| Sending | about 5 MB/s | about 186 MB in just under 40 seconds, estimated from the radio's packet counts |

That's one transfer each way, so expect yours to vary. Before the service registered each phone with the card and used an
80 MHz channel, a 13 MB video arrived at about 0.5 MB/s. While connected to a network, AirDrop shares its channel and
stays slow.

## Security

- Anyone nearby can see your computer and ask to send while you're visible. Names are whatever the sender says.
- Files are unpacked in a separate folder, moved to Downloads only when complete, and never overwrite anything.
- Links are shown and opened only when you click them, and only web links.
- The window and the transfers run as you. Only Owly's radio service has privileges, for the network.
- "Contacts Only" isn't supported.
- Blood, the language, is pre-alpha. It draws the window; the network code is Rust.

## How it works

```
app/ (Blood)  ──lines of JSON──  hoot-bridge (Rust)  ──D-Bus──  owlyd  ──  Wi-Fi card
the window                       discovery, transfers           the radio
```

| Folder | |
|---|---|
| [`app/`](app) | The window: `state.blood` is what it knows, `draw.blood` the screens, `look.blood` the shapes |
| [`owly/`](owly) | Owly at [`b611c30`](https://github.com/t4t5/owly/commit/b611c30), with [`owly bridge`](owly/crates/owly-cli/src/bridge.rs), progress and cancelling for received files, and the radio changes above. The second commit here shows exactly what's changed |
| [`pkg/`](pkg) | Blood's `ui` library, v0.0.22, without its tests |
| [`tests/`](tests) | End-to-end tests |

### Tests

None of them need a phone or root. The last two connect simulated devices over a virtual network.

```sh
blood test app
(cd owly && cargo test -p owly-awdl -p owly-radio -p owlyd -p owly-airdrop -p owly-cli)
python3 tests/bridge_e2e.py build/hoot-bridge
python3 tests/app_e2e.py build picture.png
```

`build/hoot --shot busy out.png` draws a screen to a file. The names are in [`app/shot.blood`](app/shot.blood).

## Thanks

- [Owly](https://github.com/t4t5/owly) by T4T5, which does the hard part.
- [OWL](https://github.com/seemoo-lab/owl) and [OpenDrop](https://github.com/seemoo-lab/opendrop), by the Secure
  Mobile Networking Lab at TU Darmstadt, whose research made all of this possible.
- [Samara](https://github.com/TurcanS/samara), whose published measurements explained why the RTL8852BE was slow.
- [Blood](https://github.com/anomalyco/blood), [wgpu-native](https://github.com/gfx-rs/wgpu-native) and the
  [Inter](https://rsms.me/inter/) typeface.

## License

[MIT](LICENSE). Owly ([MIT](owly/LICENSE)), Blood's `ui` ([MIT](pkg/LICENSE), [notices](pkg/THIRD-PARTY-NOTICES.md))
and Inter ([OFL](app/fonts/LICENSE.txt)) keep their own.
