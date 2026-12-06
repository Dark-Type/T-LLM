import Darwin
import Foundation

private let messageLimit = 8192
private let responseLimit = messageLimit + 192 * 1024

final class LocalSocket {
    private let listener: FileHandle

    init(path: String, agentPID: pid_t, handler: @escaping @MainActor (Peer, Data) async -> Data) throws {
        let parent = URL(fileURLWithPath: path).deletingLastPathComponent().path
        var info = stat()
        guard path.hasPrefix("/"), path.utf8.count < MemoryLayout.size(ofValue: sockaddr_un().sun_path),
              lstat(parent, &info) == 0, info.st_mode & S_IFMT == S_IFDIR,
              info.st_uid == geteuid(), info.st_mode & 0o077 == 0 else {
            throw SocketError.unsafePath
        }
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw SocketError.listen }
        listener = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        var address = sockaddr_un()
        address.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        address.sun_family = sa_family_t(AF_UNIX)
        withUnsafeMutableBytes(of: &address.sun_path) { bytes in
            bytes.copyBytes(from: path.utf8)
        }
        let bound = withUnsafePointer(to: &address) { address in
            address.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                bind(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        guard bound == 0 else { throw SocketError.listen }
        guard chmod(path, 0o600) == 0, listen(fd, 8) == 0 else {
            unlink(path)
            throw SocketError.listen
        }
        let slots = DispatchSemaphore(value: 8)
        let listener = self.listener
        DispatchQueue.global(qos: .userInitiated).async {
            while true {
                let client = accept(listener.fileDescriptor, nil, nil)
                if client < 0 {
                    if errno == EINTR { continue }
                    return
                }
                var uid: uid_t = 0
                var gid: gid_t = 0
                var pid: pid_t = 0
                var length = socklen_t(MemoryLayout<pid_t>.size)
                guard getpeereid(client, &uid, &gid) == 0, uid == geteuid(),
                      getsockopt(client, SOL_LOCAL, LOCAL_PEERPID, &pid, &length) == 0, pid == agentPID,
                      slots.wait(timeout: .now()) == .success else {
                    close(client)
                    continue
                }
                Peer(fd: client, slots: slots).read(handler)
            }
        }
    }
}

enum SocketError: LocalizedError {
    case unsafePath, listen

    var errorDescription: String? {
        switch self {
        case .unsafePath: "Choose a short socket path inside a private directory owned by this user."
        case .listen: "Could not listen on the control socket. Use a new socket path."
        }
    }
}

final class Peer: @unchecked Sendable {
    private let fd: Int32
    private let slots: DispatchSemaphore
    @MainActor var session: MacSession?

    init(fd: Int32, slots: DispatchSemaphore) {
        self.fd = fd
        self.slots = slots
        var enabled: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &enabled, socklen_t(MemoryLayout<Int32>.size))
        var readTimeout = timeval(tv_sec: 125, tv_usec: 0)
        var writeTimeout = timeval(tv_sec: 3, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &readTimeout, socklen_t(MemoryLayout<timeval>.size))
        setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &writeTimeout, socklen_t(MemoryLayout<timeval>.size))
    }

    deinit {
        close(fd)
        slots.signal()
    }

    var isAwaitingResponse: Bool {
        var byte: UInt8 = 0
        let result = recv(fd, &byte, 1, MSG_PEEK | MSG_DONTWAIT)
        return result == -1 && (errno == EAGAIN || errno == EWOULDBLOCK)
    }

    func read(_ handler: @escaping @MainActor (Peer, Data) async -> Data) {
        DispatchQueue.global(qos: .userInitiated).async {
            var data = Data()
            var buffer = [UInt8](repeating: 0, count: 1024)
            while data.count < messageLimit {
                let count = recv(self.fd, &buffer, min(buffer.count, messageLimit - data.count), 0)
                if count == -1 && errno == EINTR { continue }
                guard count > 0 else { return }
                data.append(contentsOf: buffer.prefix(count))
                if let end = data.firstIndex(of: 10) {
                    guard end == data.count - 1 else { return }
                    let request = Data(data.dropLast())
                    Task { @MainActor in
                        let response = await handler(self, request)
                        self.write(response, handler: handler)
                    }
                    return
                }
            }
        }
    }

    private func write(_ data: Data, handler: @escaping @MainActor (Peer, Data) async -> Data) {
        DispatchQueue.global(qos: .userInitiated).async {
            guard data.count < responseLimit else { return }
            var line = data
            line.append(10)
            let sent = line.withUnsafeBytes { bytes in
                guard let address = bytes.baseAddress else { return false }
                var offset = 0
                while offset < bytes.count {
                    let count = send(self.fd, address.advanced(by: offset), bytes.count - offset, 0)
                    if count == -1 && errno == EINTR { continue }
                    guard count > 0 else { return false }
                    offset += count
                }
                return true
            }
            if sent { self.read(handler) }
        }
    }
}
