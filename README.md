# Ferrovisor

**Website:** <https://louis-06.github.io/ferrovisor/>

> [!WARNING]
> **Tested on one Mac only, by its author.** Back up anything important, and do not use Ferrovisor to contain hostile code.

Ferrovisor is an open-source virtualization app for **Apple Silicon Macs**. It aims for an experience close to
Parallels Desktop, with Windows 11 ARM and arm64 Linux as guest systems. Its engine, `fv-vmm`, is written in Rust on
top of Apple's Hypervisor.framework; the interface is written in SwiftUI.

This is a personal project, not affiliated with Parallels, Microsoft, Apple or any of the distributions mentioned here.
Trademarks belong to their owners.

The app and the `fvctl` command line tool are available in English and French and follow the language of your Mac
(`FV_LANG=en` or `FV_LANG=fr` forces it for `fvctl`).

![Demo: windows moving smoothly in Windows 11, a Direct3D 12 scene, Coherence, then Ubuntu next to Windows](docs/images/demo.gif)

[Watch the full video](https://github.com/Louis-06/ferrovisor/releases/download/v1.0.0/ferrovisor-1.0.mp4) (39 s, no sound).

## Screenshots

Windows and Linux are shown in French here; the app itself is in English or French.

**Windows apps in their own macOS windows** (Coherence mode; the plain background was added to the picture):

![File Explorer and Calculator from Windows, each in its own macOS window](docs/images/windows-coherence.png)

| Creating a Windows VM | Network settings of a VM |
|---|---|
| ![New virtual machine assistant set to Windows 11 ARM](docs/images/new-windows-vm.png) | ![The Ferrovisor window: list of virtual machines and network settings of the selected one](docs/images/main-window.png) |

| Ubuntu | Kali Linux |
|---|---|
| ![Ubuntu desktop running in a virtual machine](docs/images/ubuntu-desktop.png) | ![Kali Linux desktop with a terminal, running in a virtual machine](docs/images/kali-desktop.png) |

**Network topology**: who is plugged into what, and which way each VM goes out:

![Topology window: the Internet and the Mac on the left, virtual networks in the middle, VMs on the right](docs/images/network-topology.png)

More pictures in the [networking guide](docs/en/networking-guide.md).

## Status

| Area | State |
|---|---|
| Native Rust engine (UEFI, Secure Boot, TPM 2.0, snapshots, clones) | works, lightly tested |
| VM templates; cloning from the current state or from a snapshot, with its own computer name | new |
| Automatic snapshots (hourly, daily or weekly; the oldest are removed) | new |
| Several shared folders per VM, each with its own drive or mount point | new |
| Export a VM to a single file and import it on another Mac | new |
| Up to three screens per VM, each in its own window | new |
| Linux apps in their own macOS windows (Coherence on GNOME Wayland and Xfce) | new |
| Space of files deleted in the VM given back to the Mac | new |
| Disk-only snapshot of a running VM, also with 3D (the system then starts as after a power cut) | new |
| Changing processors, memory and disk size (growing only) after creation; pausing a VM; suspending it to disk (not with 3D) | new |
| Menu bar icon, VMs started when you log in | new |
| Diagnostic report for bug reports (Help menu, or `fvctl diagnostic`) | new |
| Windows 11 ARM: unattended install, guest agent, clipboard, file sharing, drag and drop, Windows apps in macOS windows | works, lightly tested |
| Linux (Ubuntu, Debian, Fedora, Kali): cloud image or ISO, guest agent, shared folders, clipboard, drag and drop | recent, lightly tested |
| Sound: output to the Mac's speakers, no driver to install | new |
| Networking: virtual networks, DHCP, DNS, port forwarding, firewall, capture, host-only, bridges, tunnels | recent, lightly tested |
| 3D acceleration | experimental. New Windows VMs: on by default together with Secure Boot (Direct3D 11, driver signed by Microsoft; you can turn it off when creating the VM). Full-screen games follow the Mac's display, up to 120 Hz. Direct3D 12 is a first version: feature level 12_1, shader model 6.6, tried with Godot and, up to the menus, with Veloren and Thrive (Direct3D 11: Warzone 2100 and osu!lazer). Mesh shaders and part of the 64-bit atomics come after 1.0.0. No ray tracing, and no commercial game was tried yet. No OpenGL inside Windows, and Vulkan programs there cannot show a window: most offer Direct3D instead. Linux: off by default |
| Microphone (off by default, per VM) | new |
| Nested virtualization: KVM in a Linux VM (M3 or later, off by default) | experimental |
| USB: game controllers, sticks and disks | new, not yet tried with real hardware |
| Other USB devices driven by macOS (webcams, headsets…), nested virtualization in Windows, Intel Macs | not available |

### Which Macs and macOS versions?

| | |
|---|---|
| **Tested** | one Mac only: M5, 16 GB, macOS 27.3 |
| **Should work, never tried** | other Apple Silicon Macs (M1 and later) on macOS 15 or later |
| **3D acceleration** | built for macOS 26 or later with Windows VMs, macOS 15 or later with Linux VMs, but only tried on macOS 27.3; on older versions, VMs stay in 2D |
| **Does not work** | Intel Macs; macOS 14 and earlier (the engine needs an interrupt controller added in macOS 15) |

If you try another Mac or macOS version, please
[tell us how it went](https://github.com/Louis-06/ferrovisor/issues/new/choose), even when everything works.

## Install

You need an Apple Silicon Mac. For Windows, you must provide the Windows 11 ARM ISO and hold a valid license.

1. Get `Ferrovisor-<version>-arm64.dmg` from the
   [Releases](https://github.com/Louis-06/ferrovisor/releases) page. If no release is available yet, build the image
   yourself (see [Build](#build)).
2. Open it and drag `Ferrovisor.app` to Applications.
3. The app is **not notarized by Apple**, so macOS blocks the first launch. If you trust the copy you have, go to
   System Settings > Privacy & Security and click **Open Anyway**.

Or with [Homebrew](https://brew.sh), which also installs the `fvctl` command (step 3 still applies):

```sh
brew install --cask louis-06/ferrovisor/ferrovisor
```

To upgrade, shut down your VMs, quit the app, then run `brew upgrade --cask ferrovisor`. The recipe lives in
[homebrew-ferrovisor](https://github.com/Louis-06/homebrew-ferrovisor).

The app is self-contained. It asks before downloading anything. Once a day it asks GitHub whether a newer version exists;
the request contains no information about you or your Mac, and you can turn it off in the Ferrovisor menu (**Check Every
Day**). If there is one, the app shows what changed and can download the disk
image: it checks the published SHA-256, opens the image, and installs nothing by itself. From a terminal:
`fvctl update --download`.

Bridged and host-only networks need a small privileged helper, installed only at your request with your administrator
password; everything else runs under your own account. The helper only trusts the exact version of Ferrovisor it was
installed with: after an update of the app, install it again from the **Networks** window.

To use the command line tool from anywhere (Homebrew already takes care of it):

```sh
sudo ln -sf /Applications/Ferrovisor.app/Contents/MacOS/fvctl /usr/local/bin/fvctl
fvctl doctor
```

## Command line

```sh
fvctl create win11 --iso Win11_ARM64.iso --unattended
fvctl create deb --os linux --distro debian --cloud --user me --password-stdin
fvctl start deb
fvctl audio deb off          # remove the sound card (VM stopped)
fvctl --help
```

VMs are stored in `~/Library/Application Support/Ferrovisor`. Set `FV_HOME` to use another folder, for example for
testing.

VMs made with the old QEMU-based engine no longer start. They stay listed and
can be deleted; to convert one, use version 1.0.0-alpha.1, the last one that has the conversion tool.

## Build

You need the Xcode Command Line Tools and [Homebrew](https://brew.sh).

```sh
brew install rustup aarch64-elf-gcc acpica
export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
rustup default stable
rustup target add aarch64-unknown-linux-musl aarch64-pc-windows-gnullvm
```

The Windows agent also needs [llvm-mingw](https://github.com/mstorsjo/llvm-mingw); set `FV_LLVM_MINGW` to its folder.

```sh
scripts/build-firmware.sh         # UEFI firmware, built from the EDK2 sources (slow)
cargo xtask vmm --install         # native engine, copied to ~/.ferrovisor/bin
cargo xtask tpm --install         # TPM 2.0: libtpms and OpenSSL built from source (slow)
cargo xtask app                   # guest agents and app: build/Ferrovisor.app
open build/Ferrovisor.app
```

`cargo xtask dmg` builds the disk image. It also requires the 3D stack (`scripts/build-3d-stack.sh`, then
`scripts/package-3d-stack.sh`) and the Windows 3D driver signed by Microsoft: download `viogpu3d-arm64x-signed.zip` from
[viogpu-wddm v0.6](https://github.com/utmapp/viogpu-wddm/releases/tag/v0.6), then run `cargo xtask gpu-driver <archive>`, which
checks its SHA-256. `cargo xtask verify` checks a packaged app.

This procedure has not been verified on a clean Mac yet. Please report anything that is missing.

## Documentation

- [Architecture](docs/en/ARCHITECTURE.md)
- [Networking guide](docs/en/networking-guide.md)
- [Linux support design](docs/en/linux-design.md)
- [Roadmap](docs/en/ROADMAP.md)
- `docs/phase-*.md`, in French, is the development log: choices, measurements and limits of each step. Older files may
  no longer match the code.

## Contributing

Bug reports are welcome, in English or French. Include the version or commit, your Mac's chip, the macOS version and the
guest system, and remove personal data from logs first. Open an issue before starting a large change. Before submitting
code:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

For a **security vulnerability**, do not open an issue: follow [SECURITY.md](SECURITY.md).

Most of the code is written with the help of Claude (Anthropic), under the author's direction.

## License

[Apache-2.0](LICENSE), except where stated in [NOTICE](NOTICE). The app includes third-party software under other licenses,
including DXMT (LGPL-2.1-or-later). Their texts and source locations ship inside the app: **Ferrovisor > Component
Licenses…**
