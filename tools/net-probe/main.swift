// Sonde de faisabilité de l'étape 15e (pont, Ethernet USB, hôte seul).
//
// À lancer UNE fois par l'utilisateur avec `sudo` (voir scripts/net-probe.sh). Elle ne modifie
// aucun réglage du Mac : elle ouvre puis referme des interfaces vmnet temporaires et lit le
// réseau quelques secondes par BPF. Pour prouver que des trames passent vraiment, elle émet une
// demande DHCP DISCOVER (sans jamais faire de REQUEST : aucune adresse n'est réservée sur la box)
// et compte les offres reçues. Elle n'enregistre le contenu d'aucun paquet : seulement des compteurs.
//
// Questions tranchées :
//   1. vmnet fonctionne-t-il en root SANS l'entitlement com.apple.vm.networking (macOS 27) ?
//      modes partagé, hôte seul, pont sur chaque interface Ethernet/Wi-Fi active ;
//   2. à défaut, BPF (lecture + écriture de trames brutes) fonctionne-t-il sur ces interfaces ?

import Darwin
import Dispatch
import Foundation
import vmnet

var report = ""
func say(_ s: String) {
    print(s)
    report += s + "\n"
}

// MARK: - Trame DHCP DISCOVER (drapeau broadcast : l'offre revient en diffusion)

func checksum(_ b: [UInt8]) -> UInt16 {
    var sum: UInt32 = 0
    var i = 0
    while i + 1 < b.count {
        sum += UInt32(b[i]) << 8 | UInt32(b[i + 1])
        i += 2
    }
    if i < b.count { sum += UInt32(b[i]) << 8 }
    while sum >> 16 != 0 { sum = (sum & 0xffff) + (sum >> 16) }
    return ~UInt16(sum)
}

func dhcpDiscover(mac: [UInt8], xid: UInt32) -> [UInt8] {
    var bootp = [UInt8](repeating: 0, count: 240)
    bootp[0] = 1; bootp[1] = 1; bootp[2] = 6
    bootp[4] = UInt8(xid >> 24); bootp[5] = UInt8(xid >> 16 & 0xff)
    bootp[6] = UInt8(xid >> 8 & 0xff); bootp[7] = UInt8(xid & 0xff)
    bootp[10] = 0x80 // broadcast
    for i in 0..<6 { bootp[28 + i] = mac[i] }
    bootp[236] = 99; bootp[237] = 130; bootp[238] = 83; bootp[239] = 99
    bootp += [53, 1, 1, 55, 3, 1, 3, 6, 255]
    while bootp.count < 300 { bootp.append(0) }
    let udpLen = 8 + bootp.count
    var udp: [UInt8] = [0, 68, 0, 67, UInt8(udpLen >> 8), UInt8(udpLen & 0xff), 0, 0]
    udp += bootp
    let ipLen = 20 + udp.count
    var ip: [UInt8] = [0x45, 0, UInt8(ipLen >> 8), UInt8(ipLen & 0xff), 0, 0, 0, 0, 64, 17, 0, 0,
                       0, 0, 0, 0, 255, 255, 255, 255]
    let c = checksum(ip)
    ip[10] = UInt8(c >> 8); ip[11] = UInt8(c & 0xff)
    return [UInt8](repeating: 0xff, count: 6) + mac + [0x08, 0x00] + ip + udp
}

/// Offre DHCP pour notre `xid` dans une trame Ethernet ? Renvoie l'adresse proposée.
func dhcpOffer(_ f: [UInt8], xid: UInt32) -> String? {
    guard f.count > 14 + 20 + 8 + 240, f[12] == 0x08, f[13] == 0x00 else { return nil }
    let ihl = Int(f[14] & 0x0f) * 4
    guard f[14 + 9] == 17 else { return nil }
    let u = 14 + ihl
    guard f.count > u + 8 + 240, f[u] == 0, f[u + 1] == 67, f[u + 2] == 0, f[u + 3] == 68 else { return nil }
    let b = u + 8
    let x = UInt32(f[b + 4]) << 24 | UInt32(f[b + 5]) << 16 | UInt32(f[b + 6]) << 8 | UInt32(f[b + 7])
    guard f[b] == 2, x == xid else { return nil }
    return "\(f[b + 16]).\(f[b + 17]).\(f[b + 18]).\(f[b + 19])"
}

// MARK: - vmnet

func vmnetTest(label: String, mode: operating_modes_t, iface: String?) {
    say("\n== vmnet \(label) ==")
    let desc = xpc_dictionary_create(nil, nil, 0)
    xpc_dictionary_set_uint64(desc, vmnet_operation_mode_key, UInt64(mode.rawValue))
    if let iface { xpc_dictionary_set_string(desc, vmnet_shared_interface_name_key, iface) }
    let q = DispatchQueue(label: "vmnet")
    let sem = DispatchSemaphore(value: 0)
    var status = vmnet_return_t.VMNET_FAILURE
    var macStr = "?"
    var mtu: UInt64 = 0
    var maxPkt: UInt64 = 0
    guard let ifc = vmnet_start_interface(desc, q, { st, params in
        status = st
        if let params {
            if let m = xpc_dictionary_get_string(params, vmnet_mac_address_key) { macStr = String(cString: m) }
            mtu = xpc_dictionary_get_uint64(params, vmnet_mtu_key)
            maxPkt = xpc_dictionary_get_uint64(params, vmnet_max_packet_size_key)
        }
        sem.signal()
    }) else {
        say("  démarrage refusé immédiatement (pointeur nul)")
        return
    }
    if sem.wait(timeout: .now() + 10) == .timedOut {
        say("  pas de réponse en 10 s")
        return
    }
    guard status == .VMNET_SUCCESS else {
        say("  ÉCHEC : vmnet_return_t = \(status.rawValue)")
        return
    }
    say("  OK : interface ouverte, MAC \(macStr), MTU \(mtu), paquet max \(maxPkt)")

    let mac = macStr.split(separator: ":").compactMap { UInt8($0, radix: 16) }
    if mac.count == 6 {
        let xid = UInt32.random(in: 1...UInt32.max)
        var frame = dhcpDiscover(mac: mac, xid: xid)
        var written: Int32 = 1
        let wst: vmnet_return_t = frame.withUnsafeMutableBytes { raw in
            var iov = iovec(iov_base: raw.baseAddress, iov_len: raw.count)
            return withUnsafeMutablePointer(to: &iov) { iovp in
                var pd = vmpktdesc(vm_pkt_size: raw.count, vm_pkt_iov: iovp, vm_pkt_iovcnt: 1, vm_flags: 0)
                return vmnet_write(ifc, &pd, &written)
            }
        }
        say("  envoi DHCP DISCOVER : \(wst == .VMNET_SUCCESS ? "OK" : "échec \(wst.rawValue)")")
        var frames = 0
        var offer: String?
        let end = Date().addingTimeInterval(6)
        var buf = [UInt8](repeating: 0, count: Int(max(maxPkt, 2048)))
        while Date() < end && offer == nil {
            var count: Int32 = 1
            let rst: vmnet_return_t = buf.withUnsafeMutableBytes { raw in
                var iov = iovec(iov_base: raw.baseAddress, iov_len: raw.count)
                return withUnsafeMutablePointer(to: &iov) { iovp in
                    var pd = vmpktdesc(vm_pkt_size: raw.count, vm_pkt_iov: iovp, vm_pkt_iovcnt: 1, vm_flags: 0)
                    let r = vmnet_read(ifc, &pd, &count)
                    if r == .VMNET_SUCCESS && count == 1 {
                        frames += 1
                        offer = dhcpOffer(Array(raw.prefix(pd.vm_pkt_size)), xid: xid)
                    }
                    return r
                }
            }
            if rst != .VMNET_SUCCESS || count == 0 { usleep(20_000) }
        }
        say("  trames reçues : \(frames) ; offre DHCP : \(offer ?? "aucune en 6 s")")
    }
    let stopSem = DispatchSemaphore(value: 0)
    _ = vmnet_stop_interface(ifc, q) { _ in stopSem.signal() }
    _ = stopSem.wait(timeout: .now() + 5)
    say("  interface refermée")
}

// MARK: - BPF

let BIOCSETIF: UInt = 0x8020_426c
let BIOCIMMEDIATE: UInt = 0x8004_4270
let BIOCGBLEN: UInt = 0x4004_4266
let BIOCPROMISC: UInt = 0x2000_4269
let BIOCSHDRCMPLT: UInt = 0x8004_4275

func bpfTest(iface: String) {
    say("\n== BPF \(iface) ==")
    var fd: Int32 = -1
    for i in 0..<256 {
        fd = open("/dev/bpf\(i)", O_RDWR)
        if fd >= 0 || errno != EBUSY { break }
    }
    guard fd >= 0 else { say("  ÉCHEC : ouverture /dev/bpf (errno \(errno) : \(String(cString: strerror(errno))))"); return }
    defer { close(fd) }
    var ifr = ifreq()
    withUnsafeMutableBytes(of: &ifr.ifr_name) { p in
        for (i, c) in iface.utf8.prefix(15).enumerated() { p[i] = c }
    }
    guard ioctl(fd, BIOCSETIF, &ifr) == 0 else { say("  ÉCHEC : BIOCSETIF (errno \(errno))"); return }
    var one: UInt32 = 1
    _ = ioctl(fd, BIOCIMMEDIATE, &one)
    _ = ioctl(fd, BIOCSHDRCMPLT, &one)
    _ = ioctl(fd, BIOCPROMISC)
    var blen: UInt32 = 0
    _ = ioctl(fd, BIOCGBLEN, &blen)
    _ = fcntl(fd, F_SETFL, O_NONBLOCK)
    say("  OK : lié à \(iface), tampon \(blen) o")
    // Adresse MAC locale administrée et aléatoire : ne se fait passer pour aucun appareil.
    var mac: [UInt8] = (0..<6).map { _ in UInt8.random(in: 0...255) }
    mac[0] = (mac[0] & 0xfc) | 0x02
    let xid = UInt32.random(in: 1...UInt32.max)
    let frame = dhcpDiscover(mac: mac, xid: xid)
    let w = frame.withUnsafeBytes { write(fd, $0.baseAddress, $0.count) }
    say("  envoi DHCP DISCOVER (MAC de test \(mac.map { String(format: "%02x", $0) }.joined(separator: ":"))) : \(w == frame.count ? "OK" : "échec errno \(errno)")")
    var buf = [UInt8](repeating: 0, count: Int(max(blen, 4096)))
    var frames = 0
    var offer: String?
    let end = Date().addingTimeInterval(6)
    while Date() < end && offer == nil {
        let n = buf.withUnsafeMutableBytes { read(fd, $0.baseAddress, $0.count) }
        if n <= 0 { usleep(20_000); continue }
        var off = 0
        while off + 18 <= n {
            let caplen = Int(buf[off + 8]) | Int(buf[off + 9]) << 8 | Int(buf[off + 10]) << 16 | Int(buf[off + 11]) << 24
            let hdrlen = Int(buf[off + 16]) | Int(buf[off + 17]) << 8
            guard hdrlen > 0, off + hdrlen + caplen <= n else { break }
            frames += 1
            if offer == nil { offer = dhcpOffer(Array(buf[(off + hdrlen)..<(off + hdrlen + caplen)]), xid: xid) }
            off += (hdrlen + caplen + 3) & ~3
        }
    }
    say("  trames vues : \(frames) ; offre DHCP pour la MAC de test : \(offer ?? "aucune en 6 s")")
}

// MARK: - Programme

say("Sonde réseau Ferrovisor (étape 15e) — \(Date())")
say("macOS \(ProcessInfo.processInfo.operatingSystemVersionString), uid effectif \(geteuid())")
if geteuid() != 0 { say("ATTENTION : pas root ; vmnet et BPF devraient échouer (c'est attendu sans sudo).") }

var ifaces = CommandLine.arguments.dropFirst().filter { !$0.hasPrefix("-") }
if ifaces.isEmpty {
    // Interfaces Ethernet/Wi-Fi actives (enX avec adresse IPv4).
    var ptr: UnsafeMutablePointer<ifaddrs>?
    var seen = Set<String>()
    if getifaddrs(&ptr) == 0 {
        var p = ptr
        while let a = p {
            let name = String(cString: a.pointee.ifa_name)
            if name.hasPrefix("en"), a.pointee.ifa_addr?.pointee.sa_family == UInt8(AF_INET),
               a.pointee.ifa_flags & UInt32(IFF_UP | IFF_RUNNING) == UInt32(IFF_UP | IFF_RUNNING) {
                seen.insert(name)
            }
            p = a.pointee.ifa_next
        }
        freeifaddrs(ptr)
    }
    ifaces = seen.sorted()
}
say("Interfaces testées pour le pont : \(ifaces.joined(separator: ", "))")

vmnetTest(label: "partagé (NAT d'Apple)", mode: .VMNET_SHARED_MODE, iface: nil)
vmnetTest(label: "hôte seul", mode: .VMNET_HOST_MODE, iface: nil)
for i in ifaces { vmnetTest(label: "pont sur \(i)", mode: .VMNET_BRIDGED_MODE, iface: i) }
for i in ifaces { bpfTest(iface: i) }

say("\nFin. Aucun réglage du Mac n'a été modifié.")
let out = URL(fileURLWithPath: NSHomeDirectory())
    .appendingPathComponent("Library/Caches/Ferrovisor/net-probe.txt")
if let sudoUser = ProcessInfo.processInfo.environment["SUDO_USER"],
   let pw = getpwnam(sudoUser) {
    let home = String(cString: pw.pointee.pw_dir)
    let path = home + "/Library/Caches/Ferrovisor/net-probe.txt"
    try? report.write(toFile: path, atomically: true, encoding: .utf8)
    chown(path, pw.pointee.pw_uid, pw.pointee.pw_gid)
    print("Rapport : \(path)")
} else {
    try? report.write(to: out, atomically: true, encoding: .utf8)
    print("Rapport : \(out.path)")
}
