mic Touch Bar interface for Intel MacBooks with the T2 chip running Fedora 44 and a working installation of tiny-dfr 0.3.7. NEON installs on top of the stock tiny-dfr setup.

- A quick press of Fn cycles through the main panel, F1–F12, CPU and RAM graphs, and the music panel.
- The main panel shows the time and battery level and includes controls for screen brightness and keyboard backlighting.
- The music panel displays MPRIS playback information, seek controls, and an audio spectrum. Tap the spectrum to cycle through BARS, WAVE, and KITT. The spectrum uses PCM audio captured during playback.
- The AUDIO menu lets you switch input and output devices and mute or unmute the microphone.
- The panel dims after a period of inactivity. The first touch wakes it up.

## Build and test

sudo dnf install cargo rust gcc pkgconf-pkg-config cairo-devel freetype-devel \
  fontconfig-devel libinput-devel librsvg2-devel systemd-devel
bash build.sh

Run build.sh without sudo. The script checks dependencies, runs the Python and Rust tests, builds source/target/release/tiny-dfr, and checks both configuration versions with the built-in validator. If validation passes, it writes the binary’s SHA-256 checksum to build-receipt.sha256. To build offline with dependencies you’ve already downloaded, run CARGO_NET_OFFLINE=true bash build.sh.

The prebuilt archive for Fedora 44 x86_64 includes the binary and its checksum file. If you’re using this archive, you can skip the build step. To run only the Python tests, use python3 -B -m unittest discover -s tests -v.

## Install on Fedora

Make sure the stock Touch Bar works and systemctl is-active tiny-dfr.service returns active. If you already have an earlier version of NEON installed, use that version’s installer to restore stock tiny-dfr first.

sudo dnf install python3-dbus pulseaudio-utils wireplumber
sudo /usr/bin/python3 -EB install.py install

Run the install command from your graphical session. For audio, the installer uses the account that invoked sudo. You can also specify the account explicitly with install.py install --user USERNAME. If an original configuration exists, the installer backs it up to /var/lib/neon-core-v4/original.toml. It then enables a separate renderer and starts updating the graphs. If startup fails, the installer attempts to restore the stock configuration. The tiny-dfr package provides the service, udev rules, and stock resources.

On the Mac, test Fn switching, touch input, graph updates, idle dimming, seeking, and audio device selection. To troubleshoot, run:

systemctl status tiny-dfr.service neon-core-v4.service --no-pager
journalctl -b -u tiny-dfr.service -u neon-core-v4.service -n 80 --no-pager

## Rollback

sudo /usr/bin/python3 -EB /usr/local/lib/neon-core-v4/install.py rollback

Rollback restores the saved configuration and the stock tiny-dfr startup setup. If you edited the configuration manually after installation, the default rollback creates a backup and stops to avoid overwriting your changes.

## Licenses

NEON is licensed under the MIT License. The tiny-dfr v0.3.7 source code and its resources retain their original notices in source/LICENSE and source/LICENSE.material.
