Translated from the French original ([guide-reseau.md](../guide-reseau.md)), which is the reference.

# Ferrovisor networking guide

This guide explains, without jargon, how to connect your virtual machines (VMs). It only assumes that you know how to
start a VM. Every setting exists in the app (“Networks” window, a VM's detail view, “Network topology” window)
and on the command line (`fvctl`, whose help is in French: `fvctl network --help`).

## 1. The idea in one minute

A VM has one or more **network adapters**. Each adapter is plugged by a **cable** into a **virtual network**, a bit
like a port on a switch. The network decides who sees whom and which way you go out to the Internet.

To see everything at once: menu **Machine > Network topology…** (⌥⌘T), or the “Topology…” button of the “Networks” window. On the command line: `fvctl network topology` (or `--json`) describes the same nodes and links, with the same computation (without the live throughput).

## 2. Network types and when to choose them

| Type | What it is | Choose it when |
|---|---|---|
| **Shared** | The VM goes out to the Internet through the Mac (like a home router). It gets an automatic address. | The usual case: browsing, installing updates. This is the “partage” network created by default. |
| **Internal** | VMs on the same network talk to each other, with automatic addressing. No way out to the Internet. | A small lab of several VMs (server + client). |
| **Isolated** | Like Internal, but without automatic addressing unless you enable it. | A suspicious VM, or a test where you set everything by hand. |
| **Bridged** | The VM appears on your local network (or on a USB Ethernet adapter) as a real device. | It must be reachable by the other devices at home; or a dedicated USB adapter. Requires the helper (section 10). |
| **Host-only** | The VM and the Mac see each other, no one else. | Developing on the VM and reaching it from the Mac, without Internet. Requires the helper. |

## 3. Several adapters

A stopped VM can have several adapters (the VM's detail view > Network, or `fvctl vm-nic <vm> add <réseau>`). Example: one
adapter on “partage” for the Internet, a second one on an Internal network to talk to other VMs. Adapters are numbered
from 1. Changing an adapter's network is done with the VM stopped (`fvctl vm-nic <vm> set 1 <réseau>`); in the topology,
you drag the adapter from one network to another.

![Network tab of an Ubuntu VM: one adapter on “shared”, a second one on the isolated network “Lab”](../images/network-tab.png)

## 4. Addresses: DHCP, reservations, names

- **DHCP** gives an address to each adapter at startup. `fvctl network leases <réseau>` lists the addresses given out.
- A **reservation** always gives the same address to an adapter: `fvctl network reserve partage 52:54:00:… 10.0.2.50`
  (removal: `unreserve`). Useful when a port forward or another device targets that address.
- **Local DNS**: a VM is reached as `nom-de-la-vm.ferrovisor` (the VM's name) from the other VMs on the same network.

## 5. Port forwarding (reaching a VM service from the Mac)

Example: a test site listens on port 80 of the VM “web”. To open it from the Mac at
`http://127.0.0.1:8080`: `fvctl network forward add partage 8080 web 80`. Only the Mac can access it (127.0.0.1). The list and
the status: `forward list`. Removal: `forward remove 8080`.

![Networks window: port 8080 of the Mac is forwarded to port 80 of the Ubuntu VM](../images/networks.png)

## 6. Firewall

Each adapter has its own firewall, which can be changed while running. Four templates: “Allow all”, “Internet only”, “Local network
blocked”, “Cut”. You can add rules (the first one that matches wins) and see the number of
blocked packets. `fvctl firewall <vm> template internet_only`, `fvctl firewall <vm> show`.

![Firewall of an adapter: ports 80 and 443 are allowed inbound, everything else is blocked](../images/firewall.png)

## 7. The cable: cutting and reconnecting

“Cut the cable” virtually unplugs the adapter: Windows sees “cable unplugged”. It works while running and is used to
simulate a failure or to isolate a VM in an emergency. `fvctl network cut <vm>` then `reconnect`. In the topology: the
adapter's context menu.

## 8. Statistics, capture, degraded links

- **Statistics**: live throughput, counters, losses, connections (`fvctl network stats <vm>`). In the topology, the line
  between a VM and its network gets thicker and animates with the throughput.
- **Capture** (Wireshark style): `fvctl capture start <vm>` then `capture show <id>`; “Capture” window in the app.
  A simple filter is enough (`port 443`, `host 10.0.2.15 and tcp`). Traffic blocked by the firewall is marked.
- **Degraded links**: latency, jitter, loss, limited throughput, while running, with ready-made profiles (3G, 4G, poor Wi-Fi,
  Satellite…): `fvctl network shape <vm> --profile 4g`. The “delayed” counter only counts the frames actually
  held back before delivery.

## 9. Going out through a VPN or a proxy

On a Shared network, an adapter can go out through a specific Mac interface (Wi-Fi, Ethernet, VPN, Tailscale, WARP) or through
a SOCKS5 / HTTP proxy: `fvctl network egress <vm> interface utun4` or `... socks5 hôte:port --user nom` (host:port, user name). The proxy
password goes into the Keychain, never onto disk. **Safety cut-off**: if the interface or the proxy disappears, traffic is
blocked and not sent another way. After the network daemon restarts, egress stays cut until the app
(or `fvctl`) gives back the password from the Keychain, without a window: this happens by itself within a few seconds.

## 10. Bridged, USB Ethernet, Host-only and the helper

These modes need privileges that Ferrovisor does not have: a small privileged **helper**. It is never installed without your
consent. `fvctl net-helper status` says whether it is ready; `net-helper install-command` prints the command to run yourself
(with `sudo`); `net-helper uninstall-command` prints the one that removes it. In the app: “Networks” window > Helper.
`fvctl net-helper interfaces` lists the usable interfaces (USB adapters detected).
Bridging over Wi-Fi: some routers refuse several addresses on a single Wi-Fi connection; wired Ethernet is safer.

## 11. Cloudflare and Tailscale tunnels

A tunnel makes a VM service reachable from outside without opening your router. Ferrovisor drives the tools **that you
installed yourself** (`cloudflared`, `tailscale`); it downloads nothing. If the tool is somewhere other than usual,
choose its path in the tunnels window (“Choose…”) or with `fvctl tunnel tools --set`.

- **Cloudflare quick**: a temporary `https://….trycloudflare.com` address, without an account (new on every launch).
- **Cloudflare named**: your domain name, with the token from the Cloudflare dashboard (stored in the Keychain).
- **Tailscale**: accessible from your Tailscale devices; “Funnel” opens it to the whole Internet (explicit confirmation).

A tunnel exposed to the whole Internet always asks for confirmation. After the daemon restarts, a named tunnel resumes
by itself: the app reads the token from the Keychain and gives it back.

## 12. The topology

“Network topology” window: on the left the Internet and the Mac (with its interfaces), in the middle the networks (icon and color
by type), on the right the VMs, then the tunnels. The lines show cable (cut in red), firewall, degraded link,
forced egress and throughput.

- **Dragging a VM adapter from one network to another** moves it. Running VM: clear refusal, stop it first.
- **Drawing a link from a VM to a network** adds an adapter.
- **Context menu**: cut/reconnect, open capture, statistics, firewall, remove an adapter, delete a network
  (with confirmation). “+” button: create a network.
- Cards are moved with the mouse; positions and zoom are remembered (`topology-layout.json`). “Rearrange” restores the
  automatic layout. Zoom and scrolling; VoiceOver reads each element.

![Topology: the Internet and the Mac on the left, networks in the middle, VMs on the right](../images/network-topology.png)

## 13. Recipes

**Exposing a test site of my VM to my phone**
1. VM on “partage”. Port forward: `fvctl network forward add partage 8080 web 80`.
2. Tailscale tunnel (phone on the same tailnet): `fvctl tunnel add web tailscale-serve --port 8080 --mode https`, then
   `fvctl tunnel start <id>`; the address is displayed. Or Cloudflare quick if the phone does not have Tailscale.
3. Stop the tunnel (`tunnel stop <id>`) when you are done.

**Testing my app over 3G**
`fvctl network shape <vm> --profile 3g` (while running). To go back to normal: `fvctl network shape <vm> --profile none`
(see `fvctl network shape --help`). In the app: the VM's detail view > Network > “Link quality”.

**Isolating a suspicious VM**
Stop it, put its adapter on an **Isolated** network (or apply the firewall's “Cut” template, or cut the cable while running).
Start a capture to see what it tries to reach.

**Putting a VM on my local network**
1. Install the helper (section 10). 2. Create a Bridged network: `fvctl network create maison --type bridge --interface en0`.
3. VM stopped, adapter on “maison”; it receives an address from your router. A dedicated USB Ethernet adapter is more reliable than Wi-Fi.

## 14. Troubleshooting

- “VM running” message when moving an adapter: stop the VM first.
- No address in the VM: check the cable (not cut) and the firewall template.
- Bridge has no effect: `fvctl net-helper status`; the helper must be ready (“prêt”).
- Egress blocked after a lost VPN/proxy: this is intended (safety cut-off); restore it or use `network egress <vm> default`.
