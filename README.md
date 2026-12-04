
# ![NEON//CORE v4 Audio Wide](https://img.shields.io/badge/NEON%2F%2FCORE%20v4-Audio%20Wide-00D9FF?style=for-the-badge)

A dynamic Touch Bar interface for Intel MacBooks with the T2 chip running Fedora 44 and a working installation of `tiny-dfr` 0.3.7. NEON installs on top of the stock tiny-dfr setup.

- A quick press of **Fn** cycles through the main panel, **F1–F12**, **CPU/RAM graphs**, and the **music panel**.
- The main panel shows the time and battery level and includes controls for screen brightness and keyboard backlighting.
- The music panel displays MPRIS playback information, seek controls, and an audio spectrum. Tap the spectrum to cycle through **BARS**, **WAVE**, and **KITT**. The spectrum uses PCM audio captured during playback.
- The **AUDIO** menu lets you switch input and output devices and mute or unmute the microphone.
- The panel dims after a period of inactivity. The first touch wakes it up.

## Build and test

Install the build dependencies:

```bash
sudo dnf install cargo rust gcc pkgconf-pkg-config cairo-devel freetype-devel \
  fontconfig-devel libinput-devel librsvg2-devel systemd-devel
```

From the repository root, run the [build script](./build.sh) without `sudo`:

```bash
bash build.sh
```

The script checks dependencies, runs the Python and Rust tests, builds `source/target/release/tiny-dfr`, and checks both configuration versions with the built-in validator. If validation passes, it writes the binary’s SHA-256 checksum to `build-receipt.sha256`.

The prebuilt Fedora 44 x86_64 archive includes the binary and its checksum file. If you’re using that archive, you can skip the build step.

To build offline with dependencies you’ve already downloaded:

```bash
CARGO_NET_OFFLINE=true bash build.sh
```

To run only the Python tests:

```bash
python3 -B -m unittest discover -s tests -v
```

## Install on Fedora

Make sure the stock Touch Bar works and the following command returns `active`:

```bash
systemctl is-active tiny-dfr.service
```

If you already have an earlier version of NEON installed, use that version’s installer to restore stock tiny-dfr first.

Install the runtime dependencies:

```bash
sudo dnf install python3-dbus pulseaudio-utils wireplumber
```

From your graphical session, open a terminal in the project directory and run the [installer](./install.py):

```bash
sudo /usr/bin/python3 -EB install.py install
```

For audio, the installer uses the account that invoked `sudo`. To select a different account, add `--user USERNAME` to the install command and replace `USERNAME` with the account name.

If an original configuration exists, the installer backs it up to `/var/lib/neon-core-v4/original.toml`. It then enables a separate renderer and starts updating the graphs. If startup fails, the installer attempts to restore the stock configuration. The tiny-dfr package provides the service, udev rules, and stock resources.

On the Mac, test Fn switching, touch input, graph updates, idle dimming, seeking, and audio device selection. To troubleshoot, run:

```bash
systemctl status tiny-dfr.service neon-core-v4.service --no-pager
journalctl -b -u tiny-dfr.service -u neon-core-v4.service -n 80 --no-pager
```

## Rollback

```bash
sudo /usr/bin/python3 -EB /usr/local/lib/neon-core-v4/install.py rollback
```

Rollback restores the saved configuration and the stock tiny-dfr startup setup. If you edited the configuration manually after installation, the default rollback creates a backup and stops to avoid overwriting your changes.

## Licenses

NEON is licensed under the [MIT License](./LICENSE). The [tiny-dfr v0.3.7 source code](https://github.com/AsahiLinux/tiny-dfr/tree/v0.3.7) and its resources retain their original notices in [`source/LICENSE`](./source/LICENSE) and [`source/LICENSE.material`](./source/LICENSE.material).
