# Security policy

## Project status

Ferrovisor is a personal project, tested on one Mac. It has had **no independent security audit**.

- Do not run malware in it, and do not rely on it to contain a hostile system.
- Do not keep sensitive data in it without a backup elsewhere.
- The protections below are design goals tested by the author, not guarantees.

## Supported versions

| Version | Security fixes |
|---|---|
| `main` branch and the latest release | yes, best effort |
| Anything older | no |

## Reporting a vulnerability

Use GitHub's private reporting: **Security** tab, then **Report a vulnerability**. English and French are both fine.
**Do not open a public issue** for a vulnerability.

If you can, include:

- the version or commit, the macOS version, the Mac's chip and the guest system;
- what the vulnerability allows, and from where (VM, network, another account on the Mac);
- the steps, or a minimal example, to reproduce it.

Remove passwords, keys and personal data from logs and screenshots. Do not send VM disks or memory states.

One person maintains this project in their spare time. Replies are **best effort, with no guaranteed delay**. Please
allow reasonable time for a fix before publishing; 90 days is a good baseline. There is no bounty. Reporters are
credited if they wish.

Only test on your own machines and your own VMs.

## Threat model

### Untrusted

- **Everything in the VM**, including its kernel and the guest agent: its messages, files and network frames are treated
  as hostile.
- **Files you provide**: ISO and disk images, and exported VMs (`.ferrovisor`).
- **The network.**

### Trusted

- macOS, the user account running Ferrovisor, and the programs running under that account.
- **VM folders (`.fvm`).** Their settings choose which Mac folders are shared and which disks and images are attached.
  Opening a VM folder made by someone else is like running their program: only do it if you trust them.
- **The host, as seen from the VM**: the guest agent runs what the Mac asks with administrator rights inside the VM.
  Whoever controls your Mac account therefore controls your VMs.

### What matters most

- escaping the VM, or reading or writing the Mac's memory from the VM;
- reading or writing files on the Mac outside the chosen shared or transfer folder;
- gaining root on the Mac through the privileged network helper;
- bypassing the isolation between virtual networks, or a VM's firewall;
- leaking a secret (password, tunnel token, share credentials) in a log, a command argument or a file others can read;
- gaining more rights inside the VM through the guest agent;
- defeating the verification of downloaded images.

### Out of scope

- an attacker who already controls your macOS account or root;
- flaws in the guest system, macOS or dependencies (report those to their authors, and tell us too if Ferrovisor makes
  them exploitable);
- a VM that hangs itself or uses up the resources it was given;
- settings weakened on purpose.

## Protections in place

- The native engine `fv-vmm` is written in Rust and runs under your account, without root or a kernel extension.
- **The engine runs in a macOS sandbox** from the moment the VM starts. It cannot start other programs (except the file sharing
  server, which inherits the sandbox, and macOS's own disk permission dialog), read your keys, keychains, mail and browser
  data, or write to the places macOS or your terminal run at login.
- **3D commands from the VM are processed in separate processes with a stricter sandbox**: no network, no access to your files, no
  other program. Each guest program using Direct3D or Vulkan has its own process; OpenGL in Linux VMs has one per VM.
- Windows file sharing uses `fv-smbd`, an SMB3 server written in Rust. It requires credentials and does not follow links
  leading outside the shared folder. New Linux VMs use virtio-fs, with the same rule.
- Files coming from the VM are first moved out of its reach, then checked: names are validated, symbolic links are
  refused, and nothing is overwritten. Delivered files are marked as downloaded, so macOS asks before opening a program.
- The privileged network helper is optional and installed only with your consent. It runs in a sandbox, restricts the allowed
  operations, and only opens a network for the exact Ferrovisor program it was installed with: it compares the code signature
  fingerprint of the caller. After each update of the app, the helper therefore has to be installed again.
- Catalog images are verified against their SHA-256 hash.
- **Importing a VM** (`.ferrovisor` file) only creates the expected files, within size limits, in a new folder. Its hardware settings are
  kept; shared folders, attached disks and images, USB rules, custom networks and the microphone are not. The hash at the end of the
  file detects damage, not tampering: the system inside is as trustworthy as the person who gave it to you.
- **Linux apps in macOS windows** (Coherence): on GNOME, the Ferrovisor extension only answers the installed guest agent, checked by the
  path of its program, and never broadcasts the list of windows.
- Linux VM passwords are only stored hashed; the medium carrying the hash is deleted once setup is complete.
- Secure Boot is on by default when the guest system supports it.
- The Mac's microphone is off for every VM until you turn it on in the VM's settings; macOS then asks for your permission.
  The engine opens it only while a program in the VM is recording, so the macOS microphone indicator tells the truth. Once
  you have allowed it, any program in that VM can record.
- USB devices are given to a VM one at a time, by you, and no privileged helper is involved. Only disks connected over USB can be
  given, never the Mac's own disk; macOS asks for your permission each time, and the disk is unmounted from the Mac first. The VM then
  has full access to that disk: it can read, change or erase everything on it.

## Known limits

- **The engine's sandbox is not airtight.** The engine has to open the disks and folders you choose, wherever they are. An
  attacker who escaped the VM could still read and change most of your documents and use the network. macOS offers no supported way
  to write such a sandbox; if it cannot be applied, the engine says so in its log and runs without it.
- **A shared folder that contains protected places** (your whole home folder, for example) hides them from the VM: `.ssh`,
  `Library/Keychains` and the like are refused there, and so are Ferrovisor's own VMs and settings. When the share goes
  through Homebrew's Samba (an option, or a fallback for old Linux guests), a folder that contains Ferrovisor's data is refused.
- **The default network lets a VM reach services listening on the Mac's `127.0.0.1`**, through the gateway address
  `10.0.2.2`. This is handy for development, but a local service that asks for no password is then open to the VM.
- **Programs saved by a VM directly in a shared folder are not marked as downloaded.** Check them before opening them on
  the Mac.
- **Installing the network helper trusts the app you are running.** Without an Apple developer certificate, macOS cannot
  prove that the app was not modified by another program of your account before you type your password.
- **3D acceleration is experimental, and on by default for new Windows VMs** (when the Mac runs macOS 26 or later). You can
  turn it off when creating the VM or later in its settings; it stays off for Linux and for existing VMs. It makes large C and
  C++ libraries process commands from the VM, and they have only been partly reviewed. The sandbox above limits what a flaw there would
  give, but the graphics drivers of macOS still run the VM's shaders. Turn 3D off for a VM you do not trust.
- **The Windows 3D driver is a third-party binary with full rights inside the VM.** It comes from the UTM project
  (`viogpu-wddm` v0.6), is signed by Microsoft and is shipped unmodified; Ferrovisor pins the SHA-256 of each file. It
  includes a small service running as LocalSystem that sets the screen resolution. It has no rights on the Mac, and it is
  installed only when 3D is on. Secure Boot stays on and Windows is not put in test mode. A VM that received the
  older, test-signed driver keeps test mode and Secure Boot off until you turn 3D off and on again.
- **On the Windows sign-in screen, the guest agent briefly starts a copy of itself as LocalSystem** to apply the screen size
  chosen on the Mac (3D driver only). It has all its privileges removed, takes no input except the size reported by the 3D
  driver, opens no window, pipe or file, and exits at once (10 seconds at most, 20 attempts).
- **VM disks, snapshots, saved memory and exported VMs are not encrypted** by Ferrovisor. An exported file contains the whole disk and
  the TPM state: give it only to people you trust with them. Turn on FileVault. Erasing a file is not
  guaranteed on APFS.
- **The TPM state is stored next to the VM**, protected only by your account's file permissions. Losing or resetting it
  makes BitLocker ask for its recovery key: keep that key elsewhere.
- **The unattended Windows installation creates a local account with no password.** Set one.
- **Linux desktops prepared by Ferrovisor log in automatically** by default, and SSH may be enabled. Choose a strong
  password.
- **Kali** starts without Secure Boot.
- **The shared clipboard** can be read by the VM while the option is on.
- **A Cloudflare tunnel makes the target service public on the Internet.** On a bridged network, the target address is the
  one the VM announces. Ferrovisor refuses the Mac's and the router's addresses, but a hostile VM could still announce the
  address of another machine of your network. Use the default network for a tunnel to a VM you do not trust.
- **Another program of your own account can still drive Ferrovisor**, by running `fvctl` or the app like you do, and so open a
  bridge through the network helper. It gives nothing more than that: no command run as root, no file.
- **A network capture** may contain sensitive data in clear text.
- **The app is neither signed with an Apple developer account nor notarized**, so macOS cannot confirm where a copy comes
  from. Only use the image from this repository's Releases page, compare its SHA-256 with the one published there, or
  build the app yourself.
- The app embeds third-party code (OpenSSL, libtpms, EDK2, virglrenderer, DXMT and others, listed in the app's license
  folder). Fixes to these components only reach you with a new version of Ferrovisor.
