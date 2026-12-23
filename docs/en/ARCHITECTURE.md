Translated from the French original ([ARCHITECTURE.md](../ARCHITECTURE.md)), which is the reference.

# Ferrovisor — Architecture

Ferrovisor is open source virtualization software for Apple Silicon Macs,
focused on Windows 11 ARM as a guest, with the goal of an integrated experience
(Coherence mode, sharing, 3D, snapshots).

## Principles

- **Rust everywhere possible**: hypervisor, devices, storage, guest tools.
- **Swift/SwiftUI only for the macOS interface** (windows, Metal, system integration).
- **A single engine**: the `Backend` trait isolates the app from the execution engine (and allows test doubles
  in tests). `NativeBackend` is the only production implementer: `fv-vmm`, our own Rust VMM on
  Hypervisor.framework. QEMU was removed in step 17j (`docs/plan-retrait-qemu.md`); an old
  `backend:"qemu"` VM remains readable and listed as “old engine”; only version 1.0.0-alpha.1 can convert it.
- **Rust ↔ Swift bridge** through UniFFI.

![Windows 11 ARM run by fv-vmm and displayed by the SwiftUI application](../images/windows-desktop.png)

## Component map

| Crate / folder           | Language | Role |
|--------------------------|----------|------|
| `crates/fv-config`       | Rust     | VM configuration model, `.fvm` bundle on disk |
| `crates/fv-tpmd`         | Rust     | Virtual TPM 2.0 (static libtpms + OpenSSL), swtpm protocol; replaces swtpm |
| `crates/fv-backend`      | Rust     | `Backend` trait, native engine (drives `fv-vmm`, `fv-tpmd` TPM, QMP control protocol, agent relay, `fv-smbd` sharing) |
| `crates/fv-display`      | Rust     | RFB (VNC) client, shared framebuffer, macOS → XT key table |
| `crates/fv-core`         | Rust     | High-level facade: create/list/start/stop VMs, `AgentLink` link to the guest agent |
| `crates/fv-agent-relay`  | Rust     | Host relay of the agent channel (one process per VM, multi-client); logic in `fv-backend::relay` |
| `crates/fv-agent-proto`  | Rust     | JSON host ↔ agent protocol (one line per message) |
| `crates/fv-ffi`          | Rust     | UniFFI bindings exposed to Swift |
| `crates/fvctl`           | Rust     | Control CLI (tests and scripts) |
| `app/`                   | Swift    | SwiftUI macOS application |
| `guest/fv-agent`         | Rust     | Windows agent: `FerrovisorAgent` service (`--service`) + session helper |
| `crates/fv-vmm`          | Rust     | In-house hypervisor on Hypervisor.framework : Windows and Linux, virtio devices, 3D (beginnings: `docs/phase-10.md`) |
| `crates/fv-smbd`         | Rust     | SMB server of the shared folder (replaces Samba) |
| `crates/fv-net`, `fv-net-proto`, `fv-net-helper*` | Rust | Virtual networks (DHCP, DNS, firewall, capture, tunnels) and the privileged helper for bridges |
| `crates/fv-image`, `fv-catalog` | Rust | Disk image readers (qcow2, ISO) and the catalog of Linux images |
| `crates/fv-agent-linux`  | Rust     | Agent of Linux VMs |

## VM storage

`~/Library/Application Support/Ferrovisor/VMs/<nom>.fvm/`

```
config.json     configuration (fv-config)
disk.raw        system disk (sparse raw file); a VM of the old engine still has
                disk.qcow2, which Ferrovisor does not modify
efi-vars.fd     UEFI variables (copy of the EDK2 template, 64 MiB)
tpm/            state of the emulated TPM 2.0 (swtpm format, read by fv-tpmd)
snapshots/      snapshots: <id>/{meta.json, efi-vars.fd, tpm/, config.json}; the disk is cloned
                (APFS) alongside, `current` = current state
run/            sockets and PIDs at run time (qmp.sock, tpm.sock, vnc.sock, agent.sock,
                agent-engine.sock, *.pid including engine.pid and agent-relay.pid)
logs/           fv-vmm (vmm.log) / TPM (fv-tpmd) / agent relay logs
conversion-backup/  backup of an engine conversion (for `--revert`)
```

Outside the bundles, `~/Library/Application Support/Ferrovisor/` (or `$FV_HOME`) also contains
`cache/` (downloaded virtio-win ISO) and `tools/` (generated “Outils Ferrovisor” (Ferrovisor Tools) media).

## Guest agent channel (phase 3b)

```
 Windows                                         Mac (host)
 ┌──────────────────────────────┐
 │ FerrovisorAgent service      │  virtio-serial port      ┌────────────┐ agent-engine.sock ┌─────────────────┐
 │ (LocalSystem, fv-agent       │◄────────────────────────►│   fv-vmm   │◄───────────────►│ fv-agent-relay  │
 │  --service)                  │  io.github.ferrovisor.   │ (client,   │  reconnect-ms   │ (1 per VM,      │
 │       ▲ named pipe           │  agent.0                 │ reconnects)│                 │  detached)      │
 │       ▼ \\.\pipe\FerrovisorAgent│                          └────────────┘                 └──┬────┬─────────┘
 │ helper (fv-agent, session)   │                                                      agent.sock │    │ (multi-client)
 └──────────────────────────────┘                                                         app ◄───┘    └──► fvctl
```

- `fv-vmm` is a **client** of the relay (socket `<run>/agent-engine.sock`, automatic reconnection);
  the relay also listens on `run/agent.sock` for as many host clients as needed (the app and
  `fvctl` work at the same time). It broadcasts the guest to all of them, forwards clients to
  the guest, and stores the last `Hello` to replay it to new clients. Started detached with
  the VM (like swtpm, `run/agent-relay.pid`), stopped with it, and stops on its own if `fv-vmm` disappears.
- On the Windows side, the vioserial driver reserves the port for administrators and SYSTEM: a
  LocalSystem service owns it; a non-elevated helper in the user's session does everything
  that requires the session (clipboard, resolution, scale, SMB mount visible in Explorer).
- Details, findings and update procedure: `docs/phase-3b.md`.
- Mac → Windows drag and drop (Samba transfer share + `DoDragDrop` in the helper):
  `docs/phase-4a.md` (source window, watchdog and **agent update from
  the host**: `fvctl agent <vm> update`, automatic in the app).

## Roadmap

0. Foundation: Rust workspace, first engine (QEMU, removed in 17j), CLI, SwiftUI app, Windows 11 ARM installation.
1. Native Rust hypervisor: Linux boot, then Windows 11 (UEFI, TPM, NVMe/virtio, network).
2. Guest tools: clipboard, dynamic/Retina resolution, shared folders, drag and drop.
3. Snapshots, clones, advanced networking.
4. Coherence mode.
5. USB passthrough (phase 9: `usb-host`, hot plug, rules; `docs/phase-9.md`): abandoned and removed in step 17b. Replaced in step 28j by the `fv-usb` library (controllers, disks, devices without a macOS driver).
6. 3D acceleration (WDDM driver → Metal).
