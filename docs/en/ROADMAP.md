Translated from the French original ([ROADMAP.md](../ROADMAP.md)), which is the reference.

# Roadmap

Decided on 2026-12-16 (status updated on 2026-12-19). USB device capture is abandoned (it requires an
authorization that Apple reserves for registered developers); controllers and disks go another way since step 28j.

## Status as of 2026-12-23

| Work item | Status | Reference |
|---|---|---|
| Native engine `fv-vmm` (Hypervisor.framework), Windows 11 ARM | done | phases 10 to 12 |
| Secure Boot under the native engine | **done** (phase 13): Windows VM installed and booted with Ferrovisor keys, lossless conversion, no measurable cost at installation | `docs/phase-13.md` |
| Advanced networking | done (steps 15a to 15g); still to be validated by the user: bridging on a USB Ethernet adapter, tunnels with the real `cloudflared` and `tailscale` | `docs/guide-reseau.md` |
| Linux VMs (Ubuntu, Fedora, Debian, Kali) | **done** (steps 16a to 16h): cloud images, installation from an ISO, agent, desktop, sharing, clones and snapshots | `docs/phase-16*.md` |
| QEMU removed | **done** (step 17j): a single engine, no more `qemu-system-*` or `qemu-img`; an old VM stays listed and is converted with 1.0.0-alpha.1 (tool removed afterwards, phase 26g) | `docs/plan-retrait-qemu.md` |
| Changeable screen resolution (Windows and Linux) | **done** (step 20a): “Screen” settings of the app, `fvctl display`, applied while running through the virtio GPU; Windows 3D is measured in 20b | `docs/phase-20a.md` |
| Known minor defects | fixed or documented (step 18a) | `docs/phase-18a.md` |
| Windows 3D acceleration | **experimental**: viogpu3d driver signed by Microsoft, shipped in the app, compatible with Secure Boot; self-contained 3D stack (17c); Direct3D 11, off-screen Vulkan only (the driver has no `VK_KHR_swapchain`), and a first version of Direct3D 12 (up to shader model 6.0) | `docs/phase-7a.md`, `docs/phase-26.md`, `docs/phase-27.md`, `docs/phase-28.md` |
| Linux 3D acceleration | **experimental, disabled by default** (step 20c): OpenGL 4.1 through virgl (CGL, `vrend` in `fv-vmm`) accelerates the Kali and Ubuntu desktop (glmark2 6.6 times faster than llvmpipe), Vulkan through Venus (guest kernel 7.2+); `fvctl gpu VM virgl` | `docs/phase-20c.md`, `docs/phase-16g.md` |
| Templates, cloning, automatic snapshots, several shared folders, export and import, space given back to the Mac, several screens, Linux Coherence | **done** (steps 30a to 30h); still to be checked by the user in real windows | `docs/phase-30.md` |
| Windows 3D: benchmark, free games, 64-bit atomics, mesh shaders, frame pacing | **done** (steps 31a to 31e); still to try: real gameplay, a game that uses mesh shaders, M1 to M4 chips; no ray tracing with the current signed driver | `docs/phase-31.md` |

## Step 28: everyday comfort and reliability (in progress)

Done, details in `docs/phase-28.md`: change processors, memory and disk size after creation; pause and suspend; menu bar
icon and VMs started at login; updates from GitHub releases; diagnostic report; microphone; nested virtualization for Linux guests; USB controllers, sticks and disks; Direct3D 12 shader model 6.0; full trial before a release; GitHub Actions (tests, and draft releases built from source).

Tried without success: nested virtualization for Windows guests (WSL 2, Docker), see 28i.

## Step 24: preparing the publication

- **24a (done)**: VM sound (Intel HD Audio card, output only). See `docs/phase-24.md`.
- **24b**: licenses in the app, personal paths removed from the 3D stack, README and SECURITY in English.

## Step 20: display

- **20a (done)**: changeable resolution in the settings of Windows and Linux VMs (“fit to window” or
  “fixed resolution” mode, guest scale, Retina), `fvctl display`. See `docs/phase-20a.md`.
- **20b (done for Windows)**: reliability of Windows 3D measured (5 boots, D3D11 load, resizes,
  cold snapshot: no crash, TDR or leak), clearer activation (Code Integrity failure announced in 30 s instead
  of 5 min, “busy” state fixed, stale failure cleared), resolution before login explained and measured (no
  solution without a new system program: options in `docs/phase-20b.md`). Linux 3D remains paused (`docs/phase-16g.md`).
  See `docs/phase-20b.md`.
- **20c (done)**: Linux 3D: virgl (OpenGL) integrated into `fv-vmm` alongside Venus, accelerated desktop on Kali and Ubuntu, switch
  in the app and `fvctl gpu`, safety limits, command log for the Venus hang. See `docs/phase-20c.md`.
- **21a (done)**: shared folder throughput: virtio-fs (writing 1 GiB: about 250 MB/s before, 3 to 4 GB/s after), `fv-smbd`
  (Windows to Mac write: 65 MB/s before, 400 MB/s after), copying Z: to C: in Windows (3 MB/s before, 250 MB/s after, NAT TCP).
  See `docs/phase-21a.md`.

## v1 packaging: step 22a done (pre-release `1.0.0-alpha.1`)

`cargo xtask dmg` builds a self-contained `Ferrovisor.app` (`fv-vmm` engine signed with the hypervisor entitlement, TPM, `fv-smbd`,
`fv-netd`, agent relay, `fvctl`, guest agents, 3D driver, production firmware, 3D stack, network helper) and then
`dist/Ferrovisor-<version>-arm64.dmg`. The app's components take precedence over `~/.ferrovisor` (`FV_DEV_DIR` to hide it),
`cargo xtask verify` checks the app (signatures, dependencies, qemu, firmware). See `docs/phase-22a.md`.

Remaining for the final v1:

- choose the number “1.0.0” and leave alpha after the user's large tests on the complete installation;
- notarization and “Developer ID” signing if a developer account is available;
- trying the disk image on a blank Mac;
- migration of old QEMU VMs stays in v1 (decision D7), and will then be removed.

## Still to be validated by the user

- Secure Boot: a full cycle on the user's real Windows VM.
- Linux 3D (virgl): daily use on a real VM; intermittent Venus hang: see `docs/phase-20c.md`.
- Windows 3D: daily use; Direct3D 12 with real software or games. Login screen at a new size: fixed (27b).
- Network: USB bridging, tunnels.

## 3. Advanced networking (VMware Workstation Pro style): finished (steps 15a to 15g)

To be validated by the user: bridging on a USB Ethernet adapter with a cable; tunnels with the real `cloudflared` and `tailscale`. Guide: `docs/guide-reseau.md`.

Requested:
- built-in DHCP server;
- VMs connected to the Mac's USB Ethernet adapters;
- a VM going out through a Cloudflare or Tailscale tunnel;
- port forwarding manager;
- built-in traffic capture (Wireshark style).

Suggestions adopted:
- named virtual networks (isolated, private with the Mac, NAT, bridged) and several network adapters per VM;
- local DNS (`nom-de-vm.ferrovisor`, the VM's name) and DHCP reservations by MAC address;
- simulation of degraded links (latency, loss, throughput);
- per-VM firewall rules and one-click network cut;
- live network statistics per VM;
- routing a single VM through a proxy or the Mac's VPN;
- graphical topology editor (VMs, networks, bridges, tunnels).

Design: `docs/conception-reseau.md`.

To plan for: bridged mode and USB Ethernet adapters require a small privileged service on the Mac
(installation with the user's consent).

## 4. Linux VMs: done (steps 16a to 16h)

Design: `docs/conception-linux.md`. Distributions: Ubuntu, Fedora, Debian and **Kali Linux**.

## User decisions (2026-12-17)

- **Final version without QEMU: done (step 17j, 2026-12-19).** A single engine, our Rust hypervisor
  `fv-vmm`. The QEMU backend, its build scripts and the GPL patch have been removed; v1
  no longer has `qemu-system-*` or `qemu-img`. An old `backend:"qemu"` VM remains readable and needing migration
  (with version 1.0.0-alpha.1). See `docs/plan-retrait-qemu.md` (“17j fait”, 17j done).
- **Windows shared folders without Samba: done (step 19k, 2026-12-22).** Rust SMB 3 server `fv-smbd`
  (default `windows_backend = rust`, Samba as an explicit fallback). See `docs/phase-19k.md`.
- **TPM without glib: done (step 19l, 2026-12-22).** `fv-tpmd` (crate `crates/fv-tpmd`) replaces `swtpm`: a Rust daemon that links `libtpms`
  and OpenSSL statically and depends only on `libSystem`. Same command line, same protocol, same state (read back in both
  directions with the old `swtpm`); the app embeds it (`Contents/MacOS`), the old `swtpm` remains a fallback (`FV_SWTPM`). See `docs/phase-19l.md`.
- **App logic moved down into Rust, batches 1, 2 and 3: done (step 19h, 2026-12-22).** Batch 1: Linux creation, tunnels, network,
  image catalog, snapshots, engine summary and missing-tools banner (`fvctl doctor` offers the same
  installation command). Batch 2: the network topology (graph, layout, action rules) is in `fv-core` (`logic::topology*`),
  exposed by `fv-ffi`, and described by `fvctl network topology`; positions identical to the old Swift code on 8 reference
  topologies; layout 0.1 / 0.5 / 2.2 ms for 12 / 49 / 187 nodes (longer than in pure Swift because of the binding, without
  perceptible slowness). Batch 3: Coherence mode (coordinates, windows, flow, mouse, shortcuts), resizing,
  application groups and Dock relays, the rules for file transfers and the clipboard, and the capture's texts, tree,
  hexadecimal view and streams are in `fv-core` (`logic::coherence`, `resize`, `app_groups`, `file_transfer`,
  `capture`); 113 tests ported with the same values, plus frozen references produced by the old Swift (11 files,
  compared line by line); `AgentClient` was already only a wrapper around the Rust protocol; share of Rust ≈ 91%; each call
  costs 0.3 to 25 µs more than in pure Swift (0.18 ms for 60 windows), with no visible effect. Coherence mode and
  drag and drop remain to be tried by hand with a test Windows VM. See `docs/phase-19h.md`.
- **Network helper without C code: built, real tests still to do (step 19i, 2026-12-22).** The vmnet C shim is
  replaced by pure Rust (hand-written Objective-C blocks, libdispatch through FFI); `build.rs` and `csrc/` are
  removed. Tested without root with a fake vmnet; installation with `sudo` and trying a bridged/host-only VM remain
  to be done by the user. See `docs/phase-19i.md`.
- **PowerShell and C probes ported to Rust: done (step 19j, 2026-12-22).** The “host page” fix and the viogpu3d
  build tool (`fv_build_viogpu3d.exe`) replace the two `.ps1`; the D3D11 probes (`d3d11_probe`,
  `d3d11_mapstress`), the Vulkan one (`vk_probe`, crate `ash`) and the Mac's DXMT tests are in Rust. In Windows 11 ARM, outputs
  identical byte for byte to those of the C probes. Still in C: `virgl-neptune-probe.c`. See `docs/phase-19j.md`.
- **App in English, new version notice, 4 KiB granule for Windows 3D: done (phase 26, 2026-12-23).**
  Microsoft-signed 3D driver supported (Secure Boot enabled, without test mode) and shipped in the app.
  See `docs/phase-26.md`.
- **As much Rust as possible**: logic, services and guest tools in Rust; Swift limited to
  the macOS interface.

## 5. Intel Mac version (later, if possible)

Not started: the engine is written for ARM processors, and much of it would have to be rewritten.

## Future versions (after v1)

- **Direct3D 12, shader models 6.1 to 6.6**: needed by some recent games. Shader model 6.0 is done (28k).

Decided on 2026-12-16: out of v1.

- **Nested virtualization** (the Windows hypervisor inside the VM: WSL2, Docker Desktop, Sandbox,
  Hyper-V). Feasible on M5 (`hv_vm_config_set_el2_enabled`), 2 to 4 weeks (see `docs/etude-secure-launch.md`).
- **Secure Launch / custom kernel signers** (3D driver loaded with Secure Boot, without test mode): first a
  short trial of Arm's DRTM service to know whether Windows requires the Qualcomm parts; full work estimated
  at 4 to 8 months if it is possible.
