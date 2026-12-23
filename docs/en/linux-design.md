Translated from the French original ([conception-linux.md](../conception-linux.md)), which is the reference.

# Linux VM design (step 4 of the roadmap)

Written on 2026-12-17. To be validated before any code. Nothing was downloaded or built for this study: web
pages were read, local files inspected. Points marked **[to be verified]** are assumptions that a real
test must confirm (see the breakdown, section 5).

## 1. Goal and scope of v1

### 1.1 What the user must be able to do, “as in Parallels”

1. Create a Linux VM in a few clicks, in two ways:
   - **from a cloud image** (creation in one minute: disk ready, account created, desktop installed in the background);
   - **from an ISO** (the distribution's installer, assisted or automatic).
2. See the screen in the app, with **dynamic resolution** (follows the window, full screen, Retina) without any setting.
3. Text **clipboard** in both directions, **shared folder** of the Mac mounted in the guest, **drag and drop** of
   files Mac → Linux (and Linux → Mac if possible).
4. **Network**: all of 15a to 15g as is (named networks, `nom.ferrovisor` DNS, ports, firewall, capture, tunnels).
5. **3D** (Vulkan through Venus, OpenGL if a way exists), **snapshots**, **clones**, **clean shutdown** from the app.
6. **Guest tools** installed without any action (or with one command to copy), updated from the host, like the Windows agent.

### 1.2 Targeted distributions (ARM64 only; x86 Linux is not emulated)

| Priority | Distribution | Why | Forms |
|---|---|---|---|
| 1 | **Ubuntu** 26.04.1 LTS (GNOME 50) | the most widespread, reliable cloud images | desktop ISO 3.9 GB, server ISO 2.9 GB, cloud image 886 MB |
| 1 | **Fedora** Workstation 45 (44 still published) | recent kernel and Mesa, pure Wayland | Live ISO 2.8 GB, Cloud Base image 0.5 GB |
| 1 | **Debian** 13 “trixie” (13.8.0) | basis of many derivatives | netinst 703 MB, genericcloud image 324 MB |
| 2 | **Alpine** 3.25 (virt, 102 MB) | tiny image, ideal for automated tests | ISO |
| 2 | Kali, openSUSE Tumbleweed/Leap, Arch (archboot), NixOS, Linux Mint (no official ARM64) | “best effort”: same virtual hardware, no automatic recipe in v1 | ISO |

Out of scope for v1: x86/x86_64 Linux (software emulation, too slow; see Rosetta §4.9), BSD, ChromeOS, Android.

### 1.3 Desktops

- **GNOME Wayland** first: GNOME 50 **removed the X11 session** (March 2026), so Ubuntu 26.04 and Fedora 45 are
  Wayland only; no more Xorg fallback for the clipboard or for the resolution.
- KDE Plasma, Sway/wlroots, XFCE/MATE (Xorg): supported “best effort” by the same tools (the clipboard is
  easier on these desktops, see §4.5).
- No desktop (server): agent without the “session” part, serial console and SSH through `nom.ferrovisor`.

![Kali Linux desktop (XFCE) with a terminal, in a virtual machine](../images/kali-desktop.png)

### 1.4 Out of v1

Coherence mode (Linux windows on the Mac), native virtio-fs, sound, direct kernel boot, USB (already abandoned),
nested virtualization. See §6 and §8.

## 2. Inventory of what exists

`GuestOs::Linux` **already exists** in `crates/fv-config/src/config.rs`, but only serves to say “not Windows”: the
code tests `config.os == GuestOs::Windows11Arm` everywhere to enable features. The inventory below separates
three categories. Each `== Windows11Arm` test is a point to generalize; a search gives 25 occurrences
in `fv-backend`, `fv-core`, `fv-ffi`.

### 2.1 Reusable as is (independent of the guest)

| Building block | Files |
|---|---|
| `.fvm` bundle, config, disk, bundle snapshots, APFS clones | `fv-config` (`bundle.rs`, `config.rs`), `fv-core/src/snapshot.rs`, `fv-backend/src/snapshot.rs` |
| Complete network 15a to 15g: `fv-netd`, DHCP, DNS, firewall, capture, tunnels, topology, `network.adapters` (created by `Manager::create` for every VM) | `fv-net`, `fv-net-proto`, `fv-net-helper`, `fv-core/src/network.rs`, `fv-backend/src/netcards.rs` |
| Display through VNC on a Unix socket (QEMU) or in-house RFB server (native), RFB client, shared framebuffer, `SetDesktopSize` resizing | `fv-display`, `fv-vmm/src/vnc.rs`, `fv-vmm/src/dev/virtio_gpu.rs` (`GET_DISPLAY_INFO`, EDID, `DISPLAY` event) |
| Keyboard: the VMM sends Linux `KEY_*` codes (virtio-input), the XT → Linux table already exists | `fv-vmm/src/keymap.rs`, `fv-display/src/keymap.rs` |
| Ferrovisor UEFI firmware (EDK2 202611, Secure Boot built in, TPM2), key enrollment | `scripts/build-firmware.sh`, `fv-secureboot` |
| Secure Boot: `db` already contains **Microsoft UEFI CA 2011 and 2023** (hence the Ubuntu/Fedora/Debian shim), KEK 2011 and 2023, dbx | `fv-secureboot/src/ms.rs` (8 objects, SHA-256 sums recorded), `enroll.rs` |
| ISO through an AHCI/ATAPI CD drive (native), `usb-storage` (QEMU), repeatable `--cdrom` | `fv-vmm/src/dev/ahci.rs`, `fv-backend/src/native.rs` (`cdrom_images`), `qemu.rs` |
| ISO 9660/Joliet construction with `hdiutil makehybrid` (no xorriso required), SHA-256 sums, verified `curl` download | `fv-backend/src/tools_media.rs` (`sha256_file`, `verify_sha256`, `fetch_iso`, generation) |
| Sparse raw disk (native) or qcow2 (QEMU), conversion with `qemu-img` | `fv-core/src/lib.rs` (`create_sparse_raw_disk`), `fv-core/src/convert.rs` |
| Agent channel: named virtio-serial port, `fv-agent-relay` relay (multi-client), JSON protocol, `AgentLink` | `fv-agent-proto`, `fv-backend/src/relay.rs`, `fv-core/src/agent.rs` |
| ACPI shutdown: `system_powerdown` (QMP) and GED (native) | `qemu.rs` l. 587, `fv-vmm/src/dev/ged.rs` |
| Native live snapshots (2D) and QEMU internal ones | `fv-vmm/src/vmsnap.rs`, `fv-core/src/snapshot.rs` |
| Host Samba in inetd mode behind `guestfwd` 10.0.2.4:445 (two engines, unprivileged) | `fv-backend/src/sharing.rs`, `fv-net` (NAT) |

### 2.2 To be generalized

| Point | State today | Generalization |
|---|---|---|
| `GuestOs` | `Windows11Arm`, `Linux` | keep `Linux` and add `VmConfig.linux: Option<LinuxConfig>` (distribution, desktop, user, keyboard layout, installation mode); do **not** multiply the enum variants (deserialization of old `config.json` files must remain valid) |
| Creation | `Manager::create`, ISO only, `unattended` = Windows; the option is refused without an ISO | `CreateRequest` gains `image` (cloud) and `linux`; the app and `fvctl create` get one assistant per family |
| Secure Boot at creation | `prepare_new_vm_secure_boot` (Ferrovisor + Microsoft keys), fine for Linux | nothing to change; **Linux without Secure Boot** remains possible (proposed default: enabled if the distribution has a signed shim) |
| TPM | `swtpm` started if Windows (native: `missing_for_native`, QEMU: `tpm-tis`) | optional for Linux (default: disabled; useful for Fedora and Ubuntu LUKS+TPM, option); the native CRB and QEMU TIS already work |
| QEMU display | `gpu_device_arg`: `ramfb` for everything except Windows | **virtio-gpu-pci** for Linux (native DRM kernel driver); ramfb only for the firmware (see §4.3) |
| Native display | `--gpu virtio` only if Windows, disk present, no ISO; ramfb otherwise | allow `virtio` + ISO for Linux (the kernel has `virtio_gpu`) |
| Clock | QEMU `-rtc base=localtime`; native PL031 = Mac local time (`host_local_clock`) | Linux expects **UTC**: make both configurable (§4.10) |
| Agent channel | created only if Windows (`qemu.rs` l. 237, `native.rs` l. 266) | create it for Linux; the port name `io.github.ferrovisor.agent.0` becomes `/dev/virtio-ports/io.github.ferrovisor.agent.0` (udev) |
| Agent protocol | `fv-agent-proto` v1; `Hello.os_version`, `MountShare{letter, unc}`, `SetDisplayScale`, `DropFiles(UNC)` | add an `os: "windows"|"linux"` field to `Hello` (default `windows`, backward compatible), `MountShare` with an optional `mount_point`, POSIX paths; protocol version unchanged if the fields are optional |
| Agent logic | `guest/fv-agent/src/logic.rs` (4,087 lines): message router, clipboard anti-echo, `to_lf`, `run_sections`, update | extract the portable part into a `guest/fv-agent-core` crate shared by the Windows agent and the Linux agent (the `PIPE_NAME`, `PIPE_SDDL` constants, Windows DPI, `powercfg` stay on the Windows side) |
| Tools media | “Ferrovisor Tools” ISO (virtio-win drivers + .exe agent), attached over USB | a second form, **FVTOOLS-LINUX**: small ISO (static agent, systemd units, `install.sh`, .deb/.rpm packages), same `tools_media` mechanism, same caches |
| Agent update | `UpdateAgentChunk/Commit` (SHA-256 digest) | identical; the Linux agent replaces its executable and restarts the unit |
| Snapshots / clones | MAC, Samba password, fresh TPM, `run/` emptied | add for Linux: new cloud-init instance identifier, new `machine-id`, new SSH host keys, hostname (§4.11) |
| Keyboard layout | `GuestLayout::WindowsFrench` only | add the XKB layouts (fr, us, fr-mac…): “Translate” mode converts characters into keys **of the guest's layout** |
| Native engine | `native_blockers_for_config` refuses every Linux guest (“no agent, no screen driver”) | lift this refusal when the prerequisites of §4.8 are met; **QEMU first**, native afterwards |

### 2.3 Specific to Windows (nothing to port, or to be redone differently)

| Element | Files | Linux equivalent |
|---|---|---|
| `autounattend.xml`, installation media, virtio-win drivers, `Installer.cmd`, partitioning | `fv-backend/src/unattend.rs`, `tools_media.rs`, `fv-core/src/install.rs` (`Pending/Running/Finalizing` phases) | cloud-init NoCloud (`user-data`, `meta-data`, `network-config`) or kickstart/preseed/autoinstall; the installation state machine (ISO ejection, restart) is **reusable**: Linux also powers off or restarts at the end |
| Windows 11 Secure Boot/network workarounds (`LabConfig`, `BypassNRO`) | `unattend.rs` | not applicable |
| Test-mode signed `viogpudo`, `viogpu3d` drivers, `bcdedit`, `pnputil`, Secure Boot turned off for 3D | `fv-core/src/gpu3d.rs`, `guest/fv-agent/src/gpudriver.rs`, `viogpu.rs`, `phase-14.md` | **none**: the Linux kernel has `virtio_gpu` and Mesa has Venus; Linux 3D requires neither test mode nor turning off Secure Boot |
| Windows service + session helper + named pipe, SDDL ACL, `WTS_*` | `guest/fv-agent/src/service.rs`, `win.rs`, `logic.rs` | root systemd service + `systemd --user` helper + Unix socket `/run/ferrovisor/agent.sock` (§4.5) |
| Resolution through `ChangeDisplaySettingsExW`, DPI scale `DisplayConfigSetDeviceInfo` (type -4) | `win.rs`, `viogpu.rs` | resolution through the virtio-gpu driver (§4.3), scale through Mutter/KScreen or EDID |
| Win32 clipboard (`WM_CLIPBOARDUPDATE`, CF_HDROP), Ole `DoDragDrop`, `Zone.Identifier` ADS | `win.rs`, `dragdrop.rs`, `dragtarget.rs`, `export.rs` | §4.5 and §4.6 |
| Coherence (Windows windows on the Mac) | `guest/fv-agent/src/coherence.rs` (1,732 l.), `apps.rs`, `app/Sources/Ferrovisor/Coherence*.swift`, `fv-agent-proto` (`Coherence`, `WindowInfo`, `LaunchApp`, `ListWindows`) | **out of v1**: Wayland offers no generic window enumeration (§8) |
| SMB mount by drive letter (`Z:`), `drive_letter` | `SharingConfig`, `share.rs` | `mount -t cifs` (§4.6) |
| D3D11 3D (Neptune/DXMT) | `virtio_gpu3d.rs`, `build-qemu-3d-d3d.sh` | Venus (Vulkan) and, if possible, virgl (OpenGL): §4.4 |
| `virtio-balloon-pci` memory balloon (QEMU) | `qemu.rs` | exists for Linux too (`virtio_balloon` module); **absent from native** for all guests |

## 3. Findings on the virtual hardware and the engines (verified in this repository)

- Both local QEMUs (Homebrew 11.1.4 and `~/.ferrovisor/qemu-3d`) offer: `-fsdev`/`-virtfs` and `virtio-9p-pci`,
  `virtio-rng-pci`, `virtio-balloon-pci`, `virtio-sound-pci` (+ audiodev `coreaudio`), `intel-hda`, `usb-audio`,
  `virtio-gpu-pci`, and `virtio-gpu-gl-pci` for the 3D QEMU (`egl-headless` display). **No SPICE** (neither the
  `-spice` option nor the `spicevmc` chardev), **no `vhost-user-fs`** and no `vsock`.
- `fv-vmm` offers: NVMe, AHCI/ATAPI (CD), virtio-blk, virtio-net (socket to `fv-netd`), virtio-input, virtio-gpu 2D and 3D
  (**Venus and Neptune only: `FLAG_NO_VIRGL`**, so no virgl OpenGL capset), virtio-console multiport, PL011,
  PL031, pflash, fw_cfg, ramfb, TPM CRB, GED, ACPI (without IORT), device tree with **GICv2m frame** (`arm,gic-v2m-frame`,
  `msi-parent`), PSCI 1.1. **Absent**: virtio-rng, virtio-balloon, virtio-fs/9p, vsock, audio, USB.
- Resizing: the host asks for a size (VNC `SetDesktopSize`), `fv-vmm` changes `GET_DISPLAY_INFO` and the EDID,
  then raises the virtio-gpu `DISPLAY` event (`GpuHandle::request_resize`). This is exactly the mechanism that
  Linux consumes (§4.3): no adaptation of the VMM is expected.

## 4. Options studied and recommendations

### 4.1 Boot: UEFI + GRUB, or direct kernel?

| Option | For | Against |
|---|---|---|
| **UEFI (existing EDK2) + the distribution's loader** (shim + GRUB, systemd-boot) | the only path that official ISOs and cloud images support; kernel updates handled by the distribution; Secure Boot; same UEFI variables/snapshots as Windows; already tested on both engines | a few hundred ms more at boot |
| Direct kernel (`Image` + initrd loaded by the VMM, `bootargs` of the device tree; `linux-loader` crate) | boot on the order of a second, no firmware | the kernel and initrd are outside the guest: updates, modules, Secure Boot, installation ISOs impossible; each distribution on its own |

**Recommendation: UEFI, only.** The `bootargs` plumbing exists in `fdt.rs` but the “direct-kernel micro-VM”
option is postponed (§8).

Secure Boot: the `db` enrolled by `fv-secureboot` already contains `Microsoft Corporation UEFI CA 2011` **and**
`Microsoft UEFI CA 2023`. This is the sensitive point of 2026: the 2011 CA expired on 27 June 2026; Microsoft now
signs the `shim`s with the 2023 CA only (AlmaLinux announces its aarch64 `shim` signed with 2023 only).
Machines whose `db` only has 2011 will refuse new `shim`s; **ours accepts both**, so no action
(source: Red Hat, Debian wiki, LWN). To be kept as is and tested with a 2023-only `shim` (Fedora 45 or Ubuntu
26.04.1, to be verified). Unsigned or DKMS kernels (NVIDIA drivers irrelevant here, VirtualBox modules…) require MOK:
document “Secure Boot: can be disabled per VM” (already possible).

UEFI variables: `efi-vars.fd` must be kept (Debian/Ubuntu/Fedora write their `Boot####` entry there);
snapshots and clones already copy it. Verify that the fallback path `\EFI\BOOT\BOOTAA64.EFI` exists after
installation (otherwise the VM does not boot again after losing the variables) **[to be verified per distribution]**.

### 4.2 Automatic installation

| Family | Mechanism | Configuration medium | Remark |
|---|---|---|---|
| **Cloud image** (Ubuntu `.img` qcow2, Fedora Cloud Base qcow2, Debian genericcloud qcow2) | **cloud-init NoCloud**: ISO 9660 labeled `cidata` with `user-data`, `meta-data`, `network-config` | second ISO (same `hdiutil makehybrid` construction as the autounattend) | creation in one minute: the image is converted (qemu-img convert -O raw for native, qcow2 kept for QEMU), grown to `disk_gib`, `cidata` is attached. No installer, no 3 GB ISO |
| Ubuntu ISO (Subiquity server; desktop = Flutter installer `ubuntu-desktop-bootstrap`) | `autoinstall` YAML (`user-data`) on a `cidata` medium + `autoinstall` kernel parameter to avoid the confirmation question | modify the command line in GRUB (`e` key, typing, F10, sent by the host: same trick as `fvctl start`'s “Press any key to boot from CD”) | full support on the server side; **on the 26.04 desktop side the autoinstall features have known gaps** (Discourse thread) **[to be verified with the 3.9 GB ISO]** |
| Fedora Workstation Live | Kickstart, `inst.ks=hd:LABEL=OEMDRV:/ks.cfg` (a medium labeled `OEMDRV` is detected by Anaconda on its own) | second ISO | **[to be verified]** that Fedora 45's web installer accepts kickstart in Live |
| Debian netinst | Preseed (`auto=true priority=critical url=…` or `preseed/file`) | typed GRUB/ISOLINUX parameters, or a file on a second medium | reliable, but downloads the packages: 5 to 15 min |
| Others | manual assistant | — | “best effort” |

**Recommendation**: the cloud image is the **default** path for Ubuntu, Fedora and Debian (fast, reproducible, the
same cloud-init layer for all three, a single recipe to test). The desktop is installed in the background by cloud-init
(`packages: [ubuntu-desktop-minimal]`, `task-gnome-desktop`, `@workstation-product-environment`; 5 to 15 min with
network) or, at the user's choice, a **server** image is left (SSH + console). The installer ISO remains
offered in **assisted** mode (the user drives the distribution: minimal work, already covered by the attached ISO);
**automatic installation from an ISO** is a separate step (16f) because it depends on each installer.

cloud-init details to write once and test three times:
- local account (the Mac user's name by default, password chosen in the assistant or random and displayed;
  never in the logs), passwordless `sudo`, the user's SSH key if chosen, `ssh_pwauth` can be
  disabled;
- `hostname` = sanitized VM name (lowercase, `_` and spaces → `-`): the `fv-netd` DHCP/DNS publishes `nom.ferrovisor`;
- `network-config` v2 with `match: {name: "en*"}`, **no `macaddress`**: otherwise a clone, which gets a new MAC
  (already the case with `Manager::clone`), loses its network because the generated configuration is tied to the old adapter;
- `keyboard`/`locale`/`timezone` taken from the Mac;
- `runcmd`: mount the FVTOOLS-LINUX medium (`/dev/disk/by-label/FVTOOLS`) and run `install.sh` (agent, `cifs-utils`
  packages, `spice-vdagent` no), then `poweroff` if we want to reuse the “installation finished =
  shutdown” logic of `install.rs`, or simply leave it running (preferable: the agent announces `Hello`, that is the signal);
- instance-id derived from the VM's UUID; regenerated on cloning.

Download: same function as `fetch_virtio_win` (curl to `.part`, size, SHA-256, rename), with a
**catalog pinned in the repository** (official URL, size, expected SHA-256), updated by a manual script and
verified by GPG signature outside the app (Ubuntu's `SHA256SUMS.gpg`, Debian's `SHA256SUMS.sign`, Fedora's signed
`CHECKSUM`). Pinned sums avoid embedding GPG in the app. Detail: “current” cloud images change every
week; pin a dated snapshot (Ubuntu's `release-AAAAMMJJ` directory (YYYYMMDD), Debian's `current` rejected) or offer
“latest version” with verification against the signed `SHA256SUMS` downloaded at the same time (**user decision**,
§7).

The assistant as it exists today, with an official image to download:

![New virtual machine assistant, set to Linux with an Ubuntu Server image](../images/new-linux-vm.png)

### 4.3 Display, dynamic resolution, Retina

- **virtio-gpu**: the `virtio_gpu` DRM driver is in all ARM64 kernels of the three distributions. On a
  modified `GET_DISPLAY_INFO` + `DISPLAY` event, the kernel rereads the EDID and sends a hotplug; GNOME/Mutter picks the
  preferred mode of the new EDID. It is the same path that `fv-vmm` already serves to Windows. **So no agent is expected
  for resolution under GNOME** **[to be verified: first thing to test in 16a]**. Forums show that `spice-vdagent`
  is the usual tool, but that is because SPICE goes through the agent; without SPICE, it is the EDID that counts.
- Fallback (if Mutter keeps its remembered configuration): the session agent calls
  `org.gnome.Mutter.DisplayConfig.ApplyMonitorsConfig` (GNOME), `kscreen-doctor` (KDE), `wlr-randr` (wlroots), `xrandr`
  (Xorg). Existing `SetResolution` agent message.
- **Retina / HiDPI**: Windows receives `SetDisplayScale`. Linux: (a) put in the announced **EDID** a physical size
  at 200 ppi (ours is “at 100 ppi like `qemu_edid_generate`”): Mutter then chooses 200% by itself;
  (b) otherwise the agent sets the scale with `ApplyMonitorsConfig` (integer scale or fractional 125/150/175%, GNOME
  requires it as an experimental option). Recommendation: (a) first, it is zero guest code; (b) as a fallback.
- **Firmware screen** (GRUB menu): a `virtio-gpu` alone has no GOP in the current firmware: under
  native, `ramfb` is used today when an ISO is present. A Linux with `ramfb` + `virtio-gpu` sees **two
  screens** (simpledrm + virtio_gpu). To be settled by testing in 16a: (i) `ramfb` + `virtio-gpu` with
  `FV_VMM_RAMFB_ALSO` already provided in `vm.rs` and removal of the framebuffer by the DRM driver, (ii) adding
  `OvmfPkg/VirtioGpuDxe` to the firmware (`build-firmware.sh`, as AHCI was added in phase 12) for a GOP on
  virtio-gpu. I recommend (ii): a single card, consistent resolution from GRUB to the desktop.

### 4.4 3D

- On the **3D QEMU** side (`~/.ferrovisor/qemu-3d`): `virtio-gpu-gl-pci,blob=on,hostmem=4G,venus=on` + `-display egl-headless,gl=es`
  work for Windows; the Linux guest needs kernel ≥ 5.16 (Ubuntu 26.04 and Fedora 45: 6.x, so safe) and
  Mesa ≥ 24.3 (`mesa-vulkan-drivers`: `virtio` driver, packaged everywhere): **Vulkan through Venus → MoltenVK → Metal**, with
  no driver to install. The Neptune/DXMT work is not used.
- **OpenGL**: two ways. (1) **virgl** (the 3D QEMU's virglrenderer is built with EGL, ANGLE and `libepoxy`; the
  virgl capset should therefore exist): the guest's Mesa `virgl` driver speaks OpenGL ES/GL to the host, which translates through ANGLE
  to Metal. **[to be verified with the existing 3D QEMU: `glxinfo -B` in the guest]**. (2) **Zink on Venus** (OpenGL translated
  into Vulkan, no extra capset); the limit is MoltenVK (no geometry shader, missing extensions). Under
  **native**, only Venus and Neptune exist (`FLAG_NO_VIRGL`): so Vulkan + Zink, or build the virgl capset.
- Windows 3D requires Secure Boot off and a test mode; **Linux 3D does not**. It is the best contrast
  with Windows and a product argument.
- Risk: mapping granularity (host with 16 KiB pages, guest 4 KiB: an `fv-vmm` fix was already needed in
  phase 14 for the blob window; a 2026 QEMU patch “HVF map granule exceeds the guest page size” deals with the same
  problem). Live snapshots refused in 3D (already the case).

### 4.5 Clipboard, resolution, guest agent

| Option | Assessment |
|---|---|
| **A. `spice-vdagent`** (distribution package), implementing the **VDAgent** protocol on the host side (`vd_agent.h` header, BSD) on the `com.redhat.spice.0` port | zero guest code, tool already installed on many images; but it only speaks **X11/Xwayland**: the native Wayland clipboard is not read by `spice-vdagent` (freedesktop/KDE tickets, Debian users); no agent of our own (no shutdown, mounting, drag and drop): one would be needed anyway |
| **B. Ferrovisor agent for Linux, in Rust** (same protocol, same messages, same relay) | recommended: full control, **a single logic** (`fv-agent-core`), updates from the host, identical tests |
| C. `qemu-guest-agent` | gives shutdown, filesystem freeze, but neither clipboard nor resolution; absent from native (QMP-GA protocol on another port); does not replace B |

**Linux agent architecture** (follows `docs/phase-3b.md`: the port is reserved for root):

```
Linux                                                          Mac
┌─────────────────────────────────────┐   /dev/virtio-ports/    ┌──────────────┐
│ fv-agentd (root, systemd unit)      │   io.github.ferrovisor. │ fv-agent-    │
│  - owns the virtio-serial port      │◄──────────────────────► │ relay (unchanged)
│  - shutdown (systemctl poweroff),   │   agent.0               └──────┬───────┘
│    diag, update, mount cifs         │                          app / fvctl
│       ▲ Unix socket /run/ferrovisor │
│       ▼ (SO_PEERCRED, mode 0660)    │
│ fv-agent-session (per user,         │
│   systemd --user / XDG autostart)   │
│  - clipboard, scale, drop           │
└─────────────────────────────────────┘
```

Delivery: **static** `aarch64-unknown-linux-musl` binary (no glibc dependency, a single file; `cargo build`
cross-compiled from the Mac: Rust Tier 2 target, `rust-lld` linker, like the existing Windows target
`scripts/build-guest.sh`), plus systemd units, udev rule, idempotent `install.sh`. Generated `.deb` and `.rpm` packages
(`cargo-deb`, `cargo-generate-rpm`, or hand-built archives) for installations outside the cloud-init path:
the user copies one command (`sudo sh /mnt/fvtools/install.sh`). **No apt/dnf repository** hosted in v1.

**Wayland clipboard** (the real difficulty, **out of reach of a simple script**):

| Desktop | Way | Remarks |
|---|---|---|
| GNOME (Mutter) | (1) `org.freedesktop.portal.Clipboard` portal with a `RemoteDesktop` session (`ashpd` crate, MIT): the first time GNOME asks for permission, restore token afterwards; (2) **GNOME Shell extension** (JS, `St.Clipboard`, installed in `/usr/share/gnome-shell/extensions`, enabled by dconf) that talks to the agent over D-Bus: the only way without a window or prompt, but to be adapted to each major GNOME version (the APIs change); (3) `ext-data-control-v1`: **not supported by Mutter** to our knowledge **[to be verified on GNOME 50]** | starting recommendation: 2-day spike to choose between (1) and (2); do not rely on `wl-paste`, which requires a foreground window |
| KDE Plasma, Sway, Hyprland | `ext-data-control-v1` / `wlr-data-control` (`wl-clipboard-rs` crate) | works in the background |
| Xorg, Xwayland | X11 `CLIPBOARD` selection (`x11rb` crate) | also serves as GNOME fallback for Xwayland applications |
| No desktop | nothing | “no graphical session” message |

Limit to display in the app: “Wayland does not always allow clipboard between applications; under GNOME it
goes through the Ferrovisor extension”.

### 4.6 Shared folders and drag and drop

| Option | Feasibility on macOS |
|---|---|
| **Existing Samba (SMB 2/3, `guestfwd` 10.0.2.4:445)** | works as is, two engines, unprivileged; guest side: `cifs-utils` + `mount -t cifs //10.0.2.4/Mac /mnt/mac -o credentials=…,uid=…,gid=…,vers=3.1.1,nounix,serverino` by the root agent, then link/“bind” into `~/Mac`; no `inotify` through CIFS; modest performance |
| **virtio-9p** (`-fsdev local` + `virtio-9p-pci`) | **available in both local QEMUs**; QEMU has handled the Darwin host since 2022 (`mknodat`, xattr). Security: `mapped-xattr` (the `virtfs-proxy-helper` proxy is disabled under Darwin, and `passthrough` requires root): files created by the guest have modes 600/700 and their UIDs in xattrs: **poorly suited to sharing with the Mac**. Absent from native |
| `virtiofsd` (Rust, Red Hat) | **Linux only** (seccomp, namespaces, `openat2`) and QEMU on macOS has no `vhost-user`: impossible with QEMU |
| **virtio-fs written into `fv-vmm`** (FUSE server in Rust inside the VMM) | feasible: the virtio-fs device (FUSE request types `LOOKUP/GETATTR/READ/WRITE/READDIRPLUS…` on virtio queues) + a “passthrough” onto the macOS filesystem. **libkrun (Apache-2.0) already does it on macOS** (`src/devices/src/virtio/fs/macos/passthrough.rs`, to be reviewed: “semantics not 100% compatible, good enough for common cases”; part of the passthrough has to be rewritten, macOS inodes, `getattrlist`, no `O_PATH`). **Estimate: 4 to 6 weeks**, with mandatory confinement of the folder (a relative `openat` only: libkrun ticket #329 shows possible escapes) |
| Virtualization.framework (`VZVirtioFileSystemDevice`) | another engine: not retained (§4.9) |

**Recommendation**: v1 = **Samba** (reuses 100% of `sharing.rs` and of the agent's mounting logic, two
engines), with `~/Mac` created by the agent; virtio-9p as an “advanced” QEMU option **not offered by default** (xattr, 600 modes);
**native virtio-fs = later step** (16i), the only way to good performance and `inotify`.

Drag and drop Mac → Linux: under Wayland, **no application can simulate a “drop” into another**
(unlike Windows' `DoDragDrop`). Implementation: the host keeps the transfer share (`FerrovisorTransfer`),
the agent copies the files into `~/Bureau/Ferrovisor/` (Desktop) (or `~/Téléchargements/` (Downloads), as chosen) and **puts their URIs in the
clipboard** (`text/uri-list` + `x-special/gnome-copied-files`) so they can be pasted in Files. Dragging
Linux → Mac: only by copying (clipboard URIs → `ExportFiles` to `FerrovisorOutbox`). **No real
pointer drag and drop in v1**, to be announced clearly.

### 4.7 Network (15a to 15g)

Entirely reused: a `virtio-net` adapter on an `fv-netd` socket, DHCP (learned hostname: `nom.ferrovisor`), local
DNS, IP learned from the frames (15f), port forwards, firewall, capture, degraded links, tunnels, bridging, topology. To do:
(a) sanitize the DNS hostname; (b) the DHCP client of cloud images asks for `dhcp-client-identifier` by default
(`systemd-networkd`: ClientIdentifier=mac to get a reservation by MAC); (c) the “cable unplugged” bit of
`virtio-net` is handled by NetworkManager/networkd with nothing more; (d) with Samba, the share stays on 10.0.2.4
(keeping the address in bridged/host-only mode is not guaranteed: warning text already exists). Nothing else.

### 4.8 Native engine (`fv-vmm`) for Linux, compared with QEMU

| Linux need | QEMU + HVF | `fv-vmm` today | Native gap |
|---|---|---|---|
| GICv3, PSCI, timer, SMP | yes | yes (PSCI 1.1, `hv_gic_*`) | nothing |
| MSI | GICv3 + ITS absent: MSI through GICv2m | GICv2m frame + `msi-parent` in the DT | **ACPI without IORT**: Linux in ACPI mode has no MSI domain for PCI → INTx only **[to be verified]**; in DT mode (`--no-acpi`) MSI works; decide (DT for Linux, or IORT with GICv2m) |
| Disk | NVMe | NVMe, virtio-blk | nothing (NVMe boots Linux) |
| Installation CD | usb-storage | AHCI/ATAPI (firmware rebuilt in phase 12) | nothing; verify that GRUB reads El Torito on AHCI |
| Network | virtio-net | virtio-net (`fv-netd` socket) | nothing |
| Screen | virtio-gpu, `ramfb` | virtio-gpu 2D/3D, ramfb | virtio-gpu GOP at boot (§4.3) |
| Input | virtio/usb | virtio-input | nothing |
| RTC | PL031 | PL031 in **local time** | switch to UTC for Linux (§4.10) |
| ACPI shutdown | `system_powerdown` | GED (ACPI); in DT: **none** | agent only in DT mode, or add PL061 + `gpio-keys`/`gpio-poweroff` |
| Entropy | virtio-rng | **absent** | add virtio-rng (≈150 lines): without it, `getrandom` blocks longer at first boot (the M5's RNDR helps) |
| Memory | balloon | **absent** | optional |
| Agent | virtserialport | virtio-console multiport (already) | nothing; verify that `/dev/virtio-ports/<nom>` is created (udev) |
| Shared folder | Samba | Samba | virtio-fs (16i) |
| Snapshots | internal qcow2 | APFS clone + state (2D only) | nothing for Linux without 3D |
| 3D | Venus (+ virgl?) | Venus + Neptune | virgl (OpenGL) not offered |

**Recommendation**: step 16 delivered first on **QEMU**, which already knows how to boot any ARM64 Linux (standard
“virt” hardware). Native follows (16h) once the ACPI/MSI, UTC RTC, virtio-rng points are settled; it inherits one
advantage: the same live snapshots as Windows.

### 4.9 Rosetta for Linux and x86 emulation

- **Rosetta for Linux is only offered by Virtualization.framework** (`VZLinuxRosettaDirectoryShare`, mounted over
  virtio-fs then registered in `binfmt_misc`). Hypervisor.framework has no official equivalent and the Rosetta binary
  is said to check that it runs under Virtualization.framework (third-party analysis, **not official**). Our engine is
  Hypervisor.framework (QEMU or `fv-vmm`): **Rosetta is therefore not available** for Ferrovisor Linux VMs. Apple
  also states that Virtualization.framework does not boot Intel Linux, only Intel binaries within an ARM Linux.
- Possible instead: `qemu-user` + `binfmt_misc` in the guest (`qemu-user-static`/`binfmt-support` packages, 5 to 10 times
  slower than Rosetta), or **FEX-Emu** (open source, x86/x86-64 emulator for ARM64, Ubuntu/Fedora packages). The agent
  can offer “Install x86 emulation” (one command), without integrating it into the app.
- Choosing Virtualization.framework **as a third engine** for Linux VMs only (Rosetta + native virtio-fs +
  `VZVirtioGraphicsDevice` display) is a product decision, not a step of this design; cost: one more Swift
  API, no customizable UEFI Secure Boot, no `fv-netd` network (VZ only accepts a socket through
  `VZFileHandleNetworkDeviceAttachment`, usable), no machine snapshots. To be put to the user again later.

### 4.10 ACPI shutdown, clock

- Shutdown: the agent receives `Shutdown { reboot }` and calls `systemctl poweroff|reboot` (reliable, no dialog). The
  ACPI button remains the fallback: under GNOME, the button's default action may be “dialog” or “suspend”; the session
  agent sets `org.gnome.settings-daemon.plugins.power power-button-action` to `nothing` to let `logind`
  power off **[to be verified]**. In QEMU `system_powerdown` works through ACPI (GED); in native DT, GPIO is needed.
- Clock: Linux reads the RTC in **UTC**. QEMU: `-rtc base=utc` for Linux (today `localtime` for all). Native:
  `pl031::host_utc_clock()` next to `host_local_clock`. Without this, the guest time is offset by the time zone until the
  first NTP synchronization (visible in logs and `mtime`s). After the Mac sleeps, the guest's virtual
  counter lags: `systemd-timesyncd`/`chrony` catch up; the agent can send `SyncTime`
  (optional message) on wake.

### 4.11 Snapshots, clones

- Cold: internal qcow2 (QEMU) or APFS clone (native): nothing to change; `efi-vars.fd` is copied (essential so
  that `Boot####` still points to the right loader). TPM optional.
- Live: QEMU `snapshot-save`: **to be confirmed with virtio-gpu and a Linux** (as in phase 5a); native: yes in 2D.
- Clone: new MAC (existing) **and** new Linux identity: at the first boot of a clone the agent runs
  `systemd-machine-id-setup`, SSH key regeneration, `hostnamectl`, `cloud-init clean` (new `instance-id`
  supplied in a new `cidata`). A restored snapshot changes nothing (same instance).
- Grown cloud disk: `growpart`/`resize2fs` are run by cloud-init at first boot; if `disk_gib` is grown
  later, the agent offers “Extend the filesystem”.

## 5. Breakdown into steps (each deliverable and testable)

Relative sizes: S ≈ 2-3 days, M ≈ 1 week, L ≈ 2 weeks, XL ≈ 4 weeks and more. Real tests are done on
throwaway VMs in `FV_HOME=~/Library/Caches/Ferrovisor/fvh` (never the user's VMs, never `win11`/`win11-test`).

| Step | Content | Size | Real tests |
|---|---|---|---|
| **16a Foundations** | `VmConfig.linux`, generalization of the `== Windows11Arm` tests (list in §2.2), Linux creation from ISO, QEMU: `virtio-gpu-pci`, `virtio-rng-pci`, `-rtc base=utc`, 15a network without agent, serial console; Debian netinst installed by hand then restarted, ACPI shutdown; measure: resizing by EDID **without agent**, MSI, GOP; decision on the GOP (§4.3) | M | Alpine virt 102 MB (boot, network, `nom.ferrovisor`), Debian netinst 703 MB (full installation); both engines if feasible, otherwise QEMU only |
| **16b Cloud images** | pinned catalog (Ubuntu, Fedora, Debian), verified download, disk conversion/growing, `cidata` ISO (user-data, meta-data, network-config), “Create from an image” assistant, `fvctl create --image`; first login on the console, SSH through `nom.ferrovisor` | M | Debian genericcloud image 324 MB, Ubuntu `.img` 886 MB, Fedora Cloud Base 0.5 GB: created, booted, `ssh` successful, desktop installed by cloud-init (option) |
| **16c Linux agent** | `fv-agent-core` crate (extraction from `logic.rs`), `fv-agentd` + `fv-agent-session`, `Hello`, `Ping`, `Shutdown`, `Diagnose`, update from the host, FVTOOLS-LINUX medium, `install.sh`, musl build in `scripts/build-guest.sh`, `fvctl agent` works | L | one image per distribution: agent connected at first login, agent update, clean shutdown, multi-client relay |
| **16d Screen and clipboard** | Wayland spike (portal vs GNOME extension), text clipboard both directions, Retina scale (EDID 200 ppi then Mutter fallback), resolution fallback by agent | M to L, **risk** | Ubuntu 26.04 and Fedora 45 on GNOME Wayland; KDE/Sway “best effort”; non-regression test of 200 characters, accents, 1 MB |
| **16e Sharing and files** | Samba mounted by the agent (`~/Mac`), transfer share, drop by copy + URI in the clipboard, Linux → Mac export | M | SHA-256 of a 100,000-byte file and a 2 GB one in both directions, as in `docs/phase-4a.md`/`4b` |
| **16f Automatic installation from ISO** | Ubuntu (autoinstall, GRUB typing by the host), Fedora (kickstart `OEMDRV`), Debian (preseed); generalized `install.rs` state machine; progress indicator | L | Ubuntu server ISO 2.9 GB, Fedora Live 2.8 GB, Debian netinst; the 3.9 GB Ubuntu desktop ISO last (autoinstall support uncertain) |
| **16g 3D** | `display.gpu = virgl/venus` for Linux with the 3D QEMU, Vulkan test (`vulkaninfo`, `vkcube`), OpenGL (virgl then Zink), measurements; decision on virgl in `fv-vmm` | M, **risk** | Fedora 45 Workstation Live (recent Mesa), Ubuntu 26.04; `glmark2`, `vkmark`; 3D image without turning Secure Boot off |
| **16h Snapshots, clones, native engine** | clones (machine-id, SSH, instance-id), live snapshots on Linux (QEMU, native), lifting the native blocker: DT or IORT, UTC RTC, virtio-rng, GED/GPIO; engine conversion of a Linux VM | L | full snapshot/restore/clone cycle on each distribution; native boot of Alpine and Ubuntu |
| **16i Later** | native virtio-fs (4 to 6 weeks), GNOME Shell extension for the window list (“light” Coherence), direct kernel (micro-VM), audio (`virtio-sound`/HDA), native memory balloon, third engine Virtualization.framework (Rosetta) | XL | — |

Advised order: 16a, 16b, 16c, then 16d and 16e in parallel, 16f, 16g, 16h. Step 16a alone produces usable
Linux VMs (without tools); 16b makes them easy to create; 16c+16d+16e give “like Parallels”.

Each step: unit tests (construction of the QEMU/`fv-vmm` command line, `cidata`, protocol), listed real tests,
`docs/phase-16x.md` documentation, user guide at the end (like `guide-reseau.md`).

## 6. Questions for the user to settle

1. **Priority distributions**: Ubuntu 26.04.1, Fedora 45 and Debian 13 as proposed? Alpine only as a test
   image? Others that are essential (Kali, openSUSE, Arch, NixOS)?
2. **Cloud image or ISO**: cloud image (fast creation, desktop installed by cloud-init) as the **default**, and
   installation from ISO in assisted mode only (16f afterwards)? Or the reverse?
3. **Versions**: pin a dated snapshot of each image (reproducible, updated by us) or download “the
   latest” with verification of the day's signed sum?
4. **Default account**: the Mac user's name; password asked in the assistant, random and displayed once,
   or empty with automatic login (like Windows, which is simpler but less safe)? SSH key
   (`~/.ssh/id_ed25519.pub`) injected by default?
5. **Desktop**: full Ubuntu Desktop and Fedora Workstation, or minimal version? Offer “Server” as a choice?
6. **GNOME clipboard**: accept the **GNOME Shell extension** shipped by the agent (more reliable, to be maintained with each GNOME)
   or the portal with a permission prompt on first use?
7. **Engine**: QEMU first (recommended), native in 16h; or native from the start (slower to deliver, ACPI/MSI to rework)?
8. **Shared folders**: is Samba enough in v1 (no `inotify`, average performance), or is native virtio-fs
   a priority (requires the native engine)?
9. **Drag and drop**: is a copy into `~/Bureau/Ferrovisor` + URI in the clipboard enough (no mouse drop)?
10. **Linux Coherence**: rule it out of v1 for good?
11. **Virtualization.framework** as a third engine for Rosetta: rule it out?
12. **Secure Boot by default for Linux**: enabled (Microsoft shim already accepted) or disabled (fewer surprises with
    third-party kernels)?
13. **Sound**: to be planned (a desktop guest without sound is surprising)?

## 7. Resources to download (list only; nothing was downloaded)

The URLs below are those I read on 2026-12-17. The exact names of the current release are to be reconfirmed at
download time. Verification: SHA-256 sum against the signed sums file of the same directory, GPG signature
verified **outside the app** (once, by hand); the sum is then pinned in the catalog.

| Image | Official URL | Size | Verification |
|---|---|---|---|
| Alpine 3.25.1 virt aarch64 (minimal test) | `https://dl-cdn.alpinelinux.org/alpine/latest-stable/releases/aarch64/alpine-virt-3.25.1-aarch64.iso` | 102 MB | `.sha256` and `.asc` of the same directory |
| Debian 13.8.0 netinst arm64 | `https://cdimage.debian.org/debian-cd/current/arm64/iso-cd/debian-13.8.0-arm64-netinst.iso` | 703 MB | `SHA256SUMS` + `SHA256SUMS.sign` of the directory |
| Debian 13 genericcloud arm64 | `https://cdimage.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-arm64.qcow2` | 324 MB | `SHA512SUMS` of the directory (**no signature listed**; verify the sum against a second source or the index `.json`) |
| Ubuntu 26.04 server cloud arm64 | `https://cloud-images.ubuntu.com/releases/26.04/release/ubuntu-26.04-server-cloudimg-arm64.img` (qcow2 despite the extension) | 886 MB | `SHA256SUMS` + `SHA256SUMS.gpg` |
| Ubuntu 26.04.1 live server arm64 | `https://cdimage.ubuntu.com/releases/26.04.1/release/ubuntu-26.04.1-live-server-arm64.iso` | 2.9 GB | same |
| Ubuntu 26.04.1 desktop arm64 | `https://cdimage.ubuntu.com/releases/26.04.1/release/ubuntu-26.04.1-desktop-arm64.iso` | 3.9 GB | same |
| Fedora 45 Workstation Live aarch64 | `https://dl.fedoraproject.org/pub/fedora/linux/releases/45/Workstation/aarch64/iso/Fedora-Workstation-Live-45-1.4.aarch64.iso` (the main site is protected by Anubis: use it through an official mirror, e.g. `mirror.in2p3.fr`) | 2.8 GB | `Fedora-Workstation-45-1.4-aarch64-CHECKSUM` (GPG signed) |
| Fedora 44 Workstation Live aarch64 (fallback) | `…/releases/44/Workstation/aarch64/iso/Fedora-Workstation-Live-44-1.7.aarch64.iso` | 2.5 GB | `Fedora-Workstation-44-1.7-aarch64-CHECKSUM` |
| Fedora Cloud Base Generic aarch64 | `…/releases/44/Cloud/aarch64/images/Fedora-Cloud-Base-Generic-44-1.7.aarch64.qcow2` (**45 is to be confirmed in its directory**) | 504 MB | `Fedora-Cloud-44-1.7-aarch64-CHECKSUM` |

Total volume for a complete test set: about 12 GB (desktop ISOs included), of which 3 GB if limited to the cloud
images and Alpine. No extra tool to install: `qemu-img`, `hdiutil` and `curl` are enough. To build the
musl binary: `rustup target add aarch64-unknown-linux-musl` (target installation, to be asked of the user) and
`rust-lld` shipped with Rust.

## 8. Risks and unknowns

| Risk | Severity | Mitigation |
|---|---|---|
| **Wayland clipboard under GNOME**: no standard way, none without a prompt; the GNOME Shell extension breaks with each version | high | 2-day spike in 16d; plan B: X11 clipboard of Xwayland applications, or “no clipboard”, documented |
| Dynamic resolution without agent **not confirmed** under GNOME 50 | medium | first test of 16a; fallback through `DisplayConfig` in 16d |
| Firmware GOP with virtio-gpu alone; double screen with ramfb + virtio-gpu | medium | add `VirtioGpuDxe` to the firmware (rebuild ~ 20 min) |
| ACPI without IORT: no MSI for Linux; or DT without power button | medium (native only) | QEMU first; decide DT/IORT in 16h |
| Ubuntu desktop 26.04 autoinstall incomplete; Fedora kickstart in Live; slow Debian preseed | medium | cloud image by default; assisted ISO as fallback |
| OpenGL in 3D: virgl capset absent from native; Zink limited by MoltenVK | medium | Vulkan first, announce “OpenGL: experimental” |
| 16 KiB (host) and 4 KiB (guest) pages in 3D blobs | medium | phase 14 fixes already in place; test Linux |
| Cloud images: disparate signatures (Debian with no `.sign` listed) | low to medium | pinned sums, initial manual verification, dated snapshots |
| 2026 Secure Boot CA renewal: a `shim` signed with 2023 only | low | our `db` already contains 2011 and 2023 |
| Clone: network broken by a MAC bound in `netplan` | medium | `match: name: en*` in `network-config` |
| Entropy at first boot under native (no virtio-rng) | low | add virtio-rng in 16h |
| DNS name: VM names with spaces/capitals | low | hostname sanitizing, collision test |
| Local/UTC clock | low | UTC RTC for Linux from 16a |
| Native virtio-fs: confinement security (folder escape) and macOS semantics | high (16i) | relative `openat`, allow list, escape tests; separate step |
| Linux Coherence: Wayland does not enumerate windows, no per-window capture without portal | high | out of v1; GNOME Shell lead afterwards |
| GNOME updates that change Mutter's D-Bus API | medium | tests on two versions, degraded fallback |
| Rosetta: unavailable outside Virtualization.framework | information | FEX-Emu / qemu-user |

## 9. Sources

- Ubuntu: <https://cdimage.ubuntu.com/releases/26.04.1/release/>, <https://cloud-images.ubuntu.com/releases/26.04/release/>,
  autoinstall guide <https://ubuntu.com/server/docs/install/autoinstall-quickstart>, thread “Autoinstall.yaml for Ubuntu 26.04”
  <https://discourse.ubuntu.com/t/autoinstall-yaml-for-ubuntu-26-04/73083>, <https://github.com/canonical/ubuntu-desktop-provision>
- Fedora: <https://fedoraproject.org/workstation/download/>, mirror <https://mirror.in2p3.fr/pub/fedora/linux/releases/45/>
- Debian: <https://cdimage.debian.org/debian-cd/current/arm64/iso-cd/>, <https://cdimage.debian.org/images/cloud/trixie/latest/>
- Alpine: <https://dl-cdn.alpinelinux.org/alpine/latest-stable/releases/aarch64/>
- Secure Boot 2026: <https://www.redhat.com/en/blog/expiration-secure-boot-signing-certificates-2026>,
  <https://wiki.debian.org/SecureBoot/CAChanges>, <https://lwn.net/Articles/1079808/>,
  <https://wiki.almalinux.org/documentation/secure-boot-2023-certificates>
- GNOME 50 without X11: <https://www.theregister.com/2026/03/19/gnome_50/>, <https://blogs.gnome.org/alatiera/2025/06/23/x11-session-removal-faq/>
- Wayland clipboard: <https://gitlab.freedesktop.org/spice/linux/vd_agent/-/issues/26>,
  <https://gitlab.gnome.org/GNOME/mutter/-/issues/524>, <https://wayland.app/protocols/ext-data-control-v1>,
  <https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Clipboard.html>,
  <https://chromium.googlesource.com/chromium/src.git/+/main/remoting/host/linux/clipboard_gnome.cc>
- 9p on macOS: <https://lore.kernel.org/all/20220227223522.91937-12-wwcohen@gmail.com/>; virtio-fs on macOS (libkrun):
  <https://github.com/containers/libkrun>, <https://github.com/containers/libkrun/issues/329>,
  <https://listman.redhat.com/archives/virtio-fs/2021-April/003021.html>
- Venus: <https://docs.mesa3d.org/drivers/venus.html>, <https://www.qemu.org/docs/master/system/devices/virtio/virtio-gpu.html>,
  “Venus without OpenGL” patch <https://patchew.org/QEMU/20260311022752.64192-1-lucaaamaral@gmail.com>
- Rosetta: <https://developer.apple.com/documentation/virtualization/running-intel-binaries-in-linux-vms>,
  third-party analysis <https://tnk4on.github.io/libkrun-rosetta/>
- In this repository: `docs/phase-3b.md` (service + helper), `phase-4a.md`/`4b.md` (transfer), `phase-10.md` (VMM),
  `phase-12.md` (AHCI/CD), `phase-14.md` (3D, OpenGL study), `conception-reseau.md`.


## User decisions (2026-12-17)

- **Native engine first**: the final version will no longer have QEMU. The Linux steps therefore target `fv-vmm`
  from 16a on (IORT/MSI, virtio-rng, PL031 in UTC, etc.); QEMU only serves for comparison when a behavior
  is doubtful. The order of §4 is revised accordingly (the former 16h “native engine” is absorbed).
- **Kali Linux** is among the supported distributions (official arm64 images: ISO installer
  and ready-to-use images from kali.org; Xfce desktop by default, so X11: clipboard simpler
  than under GNOME Wayland).
- **As much Rust as possible**: Rust guest agent (static musl), creation tools (cloud-init NoCloud,
  `cidata` ISO) in Rust rather than in scripts.
- Default choices retained: Ubuntu 26.04, Fedora 45, Debian 13, Kali; creation from a cloud image
  by default, ISO in advanced mode; password chosen at creation; Samba in v1; drag and drop by
  copy into a folder of the guest; Secure Boot enabled; no sound, Linux Coherence or Rosetta in v1.
- Test images downloaded and verified (SHA-256 + GPG signature of the official keys) in
  `~/Library/Application Support/Ferrovisor-tests/images/`: `alpine-virt-3.25.1-aarch64.iso`,
  `ubuntu-26.04-server-cloudimg-arm64.img`.

## Revision after step 16a (native first, Kali placed)

Results of `docs/phase-16a.md` that correct this document:

- **MSI**: no IORT needed; MSI-X goes through the GICv2m frame of the MADT (proof: `/proc/interrupts`
  on Alpine and Ubuntu). §4.8 (“ACPI without IORT: INTx only”) is lifted.
- **Firmware screen**: virtio-gpu alone provides the GOP (the current firmware is enough, no `VirtioGpuDxe` to
  add, no ramfb for Linux): §4.3 is settled in favor of a single card.
- **RTC**: UTC by default under native; **ACPI shutdown**: the GED is enough under systemd; **virtio-rng** added.
- **Cloud image and cloud-init**: the qcow2 -> raw conversion and the `cidata` ISO are in Rust (`crates/fv-image`),
  the ISO 9660 + Joliet writer replaces `hdiutil makehybrid` for Linux. §4.2 (“`qemu-img`, `hdiutil`”) no
  longer applies to Linux.
- Dynamic resolution without an agent has not yet been tried under a desktop (text console only): it remains
  the first test of 16d.

Revised order of steps (the native engine is the only targeted engine, QEMU only serves for comparison):

| Step | Content | Status |
|---|---|---|
| **16a** | native foundations: configuration, ISO and cloud image creation, virtio-rng, cloud-init in Rust, Alpine and Ubuntu tests | **done** |
| **16b** | pinned catalog and verified download (Ubuntu, Debian, Fedora, **Kali**), Debian/Fedora/Kali tests as cloud images | **done** (`docs/phase-16b.md`); the Kali ISO (installer) moves to 16f |
| **16c** | Linux agent in Rust (musl), FVTOOLS-LINUX medium, shutdown/diagnostics, update | **done** (`docs/phase-16c.md`) |
| **16d** | desktop: dynamic resolution by EDID, Retina, clipboard (X11 first: **Kali Xfce**, then GNOME Wayland), XKB keyboard layouts | **done** (`docs/phase-16d.md`); XKB keyboard layouts: not done |
| **16e** | Samba shared folder, drag and drop by copy | done (since then: `fv-smbd` replaces Samba) |
| **16f** | automatic installation from ISO (Ubuntu autoinstall, Fedora kickstart, Debian preseed, **Kali preseed**) | **done** (`docs/phase-16f.md`): `answers.iso` boot medium (El Torito + signed GRUB extracted from the ISO), without modifying the ISO or breaking Secure Boot; real tests on all 4 ISOs |
| **16g** | 3D (Venus; virgl in `fv-vmm` or Zink), measurements | done (`docs/phase-20c.md`) |
| **16h** | Linux clones and snapshots (clone hostname, live snapshots under native); no more engine conversion: the removal of QEMU migrates `convert-backend` to `fv-image` | partly done in 16b (new `instance-id` and machine-id regeneration for cloud image clones) |
| **16i** | native virtio-fs, audio, memory balloon, direct kernel | later |

**Kali Linux**: same paths as Debian (arm64, UEFI, signed shim); “ready-to-use” images or ISO
installer. Xfce by default, so X11: clipboard and resolution (xrandr) will be simpler there than under GNOME
Wayland; Kali therefore serves as the first desktop for 16d. `fvctl create --os linux --distro kali` is already available.

## Revision after step 16b (cloud image catalog)

Results of `docs/phase-16b.md` that complete or correct this document:

- **Catalog pinned in Rust** (`crates/fv-catalog`): SHA-256/512 sums in the catalog, HTTPS download
  `ureq` + `rustls` with resume, progress, cancellation and verification before use; no more `curl` for images.
  No GPG verification at run time (the pinned sum is the root of trust): see §3 of `phase-16b.md`.
- **Kali image**: `tar.xz` archive containing `disk.raw`, **a 25 GiB raw image in GNU sparse tar** (and not a qcow2);
  extraction (xz and sparse tar in Rust) is done directly into the bundle in less than 9 s, without conversion.
- **Kali and Secure Boot**: the image's loader is not accepted by our `db` (“Access Denied”); Kali boots without
  Secure Boot. Its serial console opens a root shell without a password. Its adapter is named `eth0`: the 16a cloud-init
  `network-config` (`en*`) becomes `e*`.
- **Clones**: the clone of a cloud VM receives a new `instance-id` (`cidata` medium rewritten in place) and a
  per-instance `runcmd` regenerates `/etc/machine-id`; the SSH host keys are regenerated by cloud-init. Measured on
  Debian (machine-id, instance-id, SSH key, MAC all different). Remaining: clone hostname, VMs created before 16b.
- **Measurements** (creation / login prompt / ACPI shutdown): Debian 2.3 / 5.5 / 3.9 s; Fedora 2.6 / 11.3 / 3.5 s;
  Ubuntu 6.4 / 8.8 / 5.0 s; Kali 8.5 / 9.9 / 4.0 s.
- §4.2 (“cloud images: `qemu-img`, `hdiutil`”) no longer applies; §7 (“resources to download”) is replaced by
  the catalog (`fvctl images list`).

## Revision after step 16c (Linux guest agent)

Results of `docs/phase-16c.md` that complete or correct this document:

- **A single Rust agent, two guests.** The system-independent logic (update assembly, command
  execution with timeout and output limit, “session absent” replies) is in `guest/fv-agent-core`; the Linux
  agent (`guest/fv-agent-linux`) is a static `aarch64-unknown-linux-musl` binary of about 0.9 MB (rust-lld,
  `+crt-static`), with no system dependency. There is neither `fv-agentd` nor an `install.sh` script: installation is
  built into the binary (`fv-agent install|uninstall|status|secure-console`).
- **Protocol**: `HostMessage::Info` and `GuestMessage::Info` (distribution, kernel, hostname, adapters with IPs),
  `os` field of `Hello` (empty = Windows, old agent). No clock synchronization (the protocol has none;
  the time remains that of the engine's RTC) nor file transfer (step 16e). The location of the session
  helper (16d) is reserved: `/run/ferrovisor/agent.sock`, session messages get the reply “absent”.
- **Installation without Internet**: the agent travels in the `cidata` medium (a single extra unit to attach, it follows
  clones) and a `runcmd` command mounts it and runs `fv-agent install`; the FVTOOLS-LINUX medium (ISO written by
  `fv-image`) is for existing VMs or those installed from an ISO.
- **SELinux (Fedora)**: binary in `/usr/local/sbin` (inherited `bin_t` type), unit in `/etc/systemd/system`,
  `restorecon`; the service runs as `unconfined_service_t`, `getenforce` stays `Enforcing`, no AVC denial.
- **Shutdown**: `fvctl stop` and the app go through the agent if it answers (ACPI fallback), for Linux as for Windows.
- **Kali**: the image opens a root shell without a password on the serial console and tty1 through two systemd overrides
  (`agetty --autologin root`). `fv-agent secure-console` renames them to `.ferrovisor-off` at first boot; the
  console then asks for the created account.
- **To be done later**: file transfer and sharing (16e), session helper (16d), clock
  synchronization if the need is confirmed, update signing (today SHA-256 and architecture, trusted host-guest channel).

## Revision after step 16d (screen and clipboard)

- **Resolution**: the `virtio-gpu` EDID is enough (no agent) under GNOME Wayland and Xfce X11, as expected. The session
  helper (`fv-agent session`, same binary, launched by `/etc/xdg/autostart`) only sets the 200% scale and serves as a fallback.
- **GNOME Wayland clipboard**: GNOME Shell extension shipped with the agent (the `RemoteDesktop` portal imposes a
  permission and a permanent indicator). It is reduced to the bare minimum (subscription reserved for the installed agent, signal
  sent directly, never broadcast); limits in `docs/phase-16d.md` §4. Xfce/X11: direct x11rb.
- **Helper socket**: `/run/ferrovisor/agent.sock`, checked by `SO_PEERCRED` (user of the active session
  of `seat0`) then by the peer's program (`/proc/<pid>/exe` = installed agent); the helper can only send
  session messages; the “clipboard disabled” setting is also applied on the service side.
- **Protocol**: `ClipboardSharing`, `Session`/`SessionInfo`, `GuestInfo.session`. The Windows agent ignores them (it no
  longer compiled without this case: fixed in 16d).

## Revision after step 16e

See `docs/phase-16e.md` for the measurements. Decisions that complete or correct what precedes:

- **Linux shared folder**: Samba (Homebrew) on the Mac, reached through the `10.0.2.4:445` forward
  of the `fv-vmm` NAT, mounted by the agent with the `mount(2)` system call (CIFS, without
  `cifs-utils`), under `/media/ferrovisor-<nom>`. A single level under `/media`: GLib only shows
  `/media/<x>` as a volume (verified with `gio mount -l` and by screenshot), so `/media/ferrovisor/Mac`
  was ruled out. Owner = main user, `0700/0600` (`0500/0400` when read-only),
  `nosuid,nodev`. The SMB password (random, per VM) is never passed as an argument; it is
  stored in `/etc/ferrovisor/share.conf` (root, 0600) to remount at boot without
  waiting for the host, as a background task (boot and shutdown never blocked).
- **To do without Samba**: SMB server in Rust on the same forward, or virtio-fs (FUSE
  daemon in Rust on the host side, `mount -t virtiofs`, without network or secret). Not implemented.
- **Transfer**: `FerrovisorTransfer` folders (read-only, Mac to guest) and
  `FerrovisorOutbox` (guest to Mac), mounted for the duration of a transfer; the copy is done with the
  user's rights (`setfsuid`), without overwriting or symbolic links, with cancellation and
  rollback. On the host side, an exported folder containing a symbolic link is refused.
- **Samba sockets**: macOS `sun_path` limited to 103 bytes; beyond a bundle path of 62
  bytes, Samba's working directories go into `~/.ferrovisor/sock/<hash>/`.
- **Language, time zone, keyboard**: values from the Mac strictly validated (`fv_agent_proto::regional`).
  With the agent, cloud-init only sets the time zone (its `locale` and `keyboard` modules fail on
  Debian 13); the agent installs the language packages when the network is there and sets the rest.
- **`cidata` medium**: kept as long as the first configuration is not finished; the agent
  publishes `provision` (`none`, `running`, `done`, `failed`) in the session state, the relay sets a
  marker, the manager detaches (overwrites then deletes) the medium at shutdown or at the next
  boot. A clone of an already detached VM receives a fresh medium without a password (new
  `instance-id`, clone hostname).
