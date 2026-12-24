import Darwin
import Foundation

// Socket Unix minimale (flux) : un serveur qui accepte, des connexions qui lisent sur un fil
// dédié et écrivent d'où l'on veut. Les rappels arrivent sur des fils d'arrière-plan.

public enum UnixSocketError: Error, Equatable {
    case pathTooLong
    case system(String, Int32)
}

private func sockaddrUnix(_ path: String) throws -> sockaddr_un {
    var addr = sockaddr_un()
    addr.sun_family = sa_family_t(AF_UNIX)
    let bytes = Array(path.utf8)
    let capacity = MemoryLayout.size(ofValue: addr.sun_path)
    guard bytes.count < capacity else { throw UnixSocketError.pathTooLong }
    withUnsafeMutableBytes(of: &addr.sun_path) { raw in
        raw.copyBytes(from: bytes)
        raw[bytes.count] = 0
    }
    return addr
}

private func bindOrConnect(
    _ fd: Int32, _ path: String, _ call: (Int32, UnsafePointer<sockaddr>, socklen_t) -> Int32
) throws -> Int32 {
    var addr = try sockaddrUnix(path)
    return withUnsafePointer(to: &addr) {
        $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
            call(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
        }
    }
}

private func makeStreamSocket() throws -> Int32 {
    let fd = socket(AF_UNIX, SOCK_STREAM, 0)
    guard fd >= 0 else { throw UnixSocketError.system("socket", errno) }
    var on: Int32 = 1
    setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &on, socklen_t(MemoryLayout<Int32>.size))
    return fd
}

/// Une connexion (côté serveur ou client).
public final class UnixConnection: @unchecked Sendable {
    private let fd: Int32
    private let lock = NSLock()
    private var closed = false
    private var readerRunning = false
    private var fdClosed = false
    /// File des envois et fermetures différés : un correspondant bloqué ne retient pas l'appelant.
    private let writer = DispatchQueue(label: "fv-proxy-write")

    init(fd: Int32) {
        self.fd = fd
        // Un correspondant bloqué ne doit pas bloquer l'app : l'écriture abandonne après 1 s.
        var tv = timeval(tv_sec: 1, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
    }

    deinit { close() }

    public var isClosed: Bool {
        lock.lock()
        defer { lock.unlock() }
        return closed
    }

    /// Écrit tout `data` ; `false` si la connexion est fermée ou bloquée. Un échec la ferme : une
    /// ligne à moitié écrite rendrait la suite illisible.
    @discardableResult
    public func send(_ data: Data) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard !closed else { return false }
        var offset = 0
        while offset < data.count {
            let n = data.withUnsafeBytes { raw in
                write(fd, raw.baseAddress! + offset, data.count - offset)
            }
            if n < 0 {
                if errno == EINTR { continue }
                closeLocked()
                return false
            }
            offset += n
        }
        return true
    }

    @discardableResult
    public func send<T: Encodable>(_ message: T) -> Bool {
        guard let line = ProxyWire.encode(message) else { return false }
        return send(line)
    }

    /// Envoie hors du fil appelant, dans l'ordre des appels.
    public func post<T: Encodable>(_ message: T) {
        guard let line = ProxyWire.encode(message) else { return }
        writer.async { self.send(line) }
    }

    /// Ferme après les envois déjà demandés par `post`.
    public func closeAfterPosts() {
        writer.async { self.close() }
    }

    /// Lit sur un fil dédié jusqu'à la fermeture : `onLine` pour chaque ligne reçue, puis
    /// `onClose` une fois (fermeture du correspondant ou `close()`).
    public func startReading(
        onLine: @escaping @Sendable (Data) -> Void, onClose: @escaping @Sendable () -> Void
    ) {
        let fd = self.fd
        lock.lock()
        readerRunning = true
        lock.unlock()
        let thread = Thread { [self] in
            var lines = LineBuffer()
            var chunk = [UInt8](repeating: 0, count: 4096)
            while !isClosed {
                var p = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)
                let r = poll(&p, 1, 200)
                if r < 0 && errno != EINTR { break }
                if r <= 0 { continue }
                let n = read(fd, &chunk, chunk.count)
                if n == 0 || (n < 0 && errno != EINTR && errno != EAGAIN) { break }
                if n > 0 {
                    for line in lines.append(Data(chunk[0..<n])) { onLine(line) }
                }
            }
            lock.lock()
            readerRunning = false
            closed = true
            if !fdClosed {
                fdClosed = true
                Darwin.close(fd)
            }
            lock.unlock()
            onClose()
        }
        thread.name = "fv-proxy-socket"
        thread.start()
    }

    public func close() {
        lock.lock()
        defer { lock.unlock() }
        closeLocked()
    }

    private func closeLocked() {
        guard !closed else { return }
        closed = true
        shutdown(fd, SHUT_RDWR)
        // Le fil de lecture, s'il existe, ferme le descripteur en sortant (pas de réutilisation
        // du numéro pendant qu'il lit).
        if !readerRunning && !fdClosed {
            fdClosed = true
            Darwin.close(fd)
        }
    }
}

/// Serveur : accepte les connexions sur `path` (0600).
public final class UnixServer: @unchecked Sendable {
    public let path: String
    private let fd: Int32
    private let lock = NSLock()
    private var stopped = false
    private var accepting = false
    private var fdClosed = false

    /// Crée la socket (supprime un fichier du même nom resté d'un plantage) et écoute.
    public init(path: String) throws {
        self.path = path
        let dir = (path as NSString).deletingLastPathComponent
        try FileManager.default.createDirectory(
            atPath: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        unlink(path)
        let fd = try makeStreamSocket()
        do {
            guard try bindOrConnect(fd, path, { bind($0, $1, $2) }) == 0 else {
                throw UnixSocketError.system("bind", errno)
            }
            chmod(path, 0o600)
            guard listen(fd, 16) == 0 else { throw UnixSocketError.system("listen", errno) }
        } catch {
            Darwin.close(fd)
            throw error
        }
        self.fd = fd
    }

    /// Accepte sur un fil dédié ; `onConnection` reçoit chaque nouvelle connexion.
    public func start(onConnection: @escaping @Sendable (UnixConnection) -> Void) {
        let fd = self.fd
        lock.lock()
        accepting = true
        lock.unlock()
        let thread = Thread { [self] in
            while !isStopped {
                var p = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)
                let r = poll(&p, 1, 200)
                if r <= 0 { continue }
                let client = accept(fd, nil, nil)
                if client >= 0 { onConnection(UnixConnection(fd: client)) }
            }
            lock.lock()
            accepting = false
            if !fdClosed {
                fdClosed = true
                Darwin.close(fd)
            }
            lock.unlock()
        }
        thread.name = "fv-proxy-accept"
        thread.start()
    }

    private var isStopped: Bool {
        lock.lock()
        defer { lock.unlock() }
        return stopped
    }

    public func stop() {
        lock.lock()
        let was = stopped
        stopped = true
        // Le fil d'accept ferme le descripteur en sortant (au prochain tour de `poll`).
        if !accepting && !fdClosed {
            fdClosed = true
            Darwin.close(fd)
        }
        lock.unlock()
        guard !was else { return }
        unlink(path)
    }

    deinit { stop() }
}

/// Se connecte à la socket d'écoute de l'app.
public func connectUnix(path: String) throws -> UnixConnection {
    let fd = try makeStreamSocket()
    guard try bindOrConnect(fd, path, { connect($0, $1, $2) }) == 0 else {
        let e = errno
        Darwin.close(fd)
        throw UnixSocketError.system("connect", e)
    }
    return UnixConnection(fd: fd)
}
