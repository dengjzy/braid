import NetworkExtension

final class Provider: NEPacketTunnelProvider {
    private let reader = DispatchQueue(label: "org.braidmesh.packets")
    private let lock = NSLock()
    private var running = false
    private var active: Bool {
        lock.lock()
        defer { lock.unlock() }
        return running
    }

    private func call(_ op: String, _ param: String = "") -> String {
        let dir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].path
        guard let ptr = braid_command(dir, op, param) else { return "!Rust core unavailable" }
        defer { braid_free(ptr) }
        return String(cString: ptr)
    }

    override func startTunnel(options: [String: NSObject]?, completionHandler: @escaping (Error?) -> Void) {
        let card = (protocolConfiguration as? NETunnelProviderProtocol)?.providerConfiguration?["peer"] as? String ?? ""
        func fail(_ reason: String) {
            completionHandler(NSError(domain:"Braid",code:1,userInfo:[NSLocalizedDescriptionKey:reason]))
        }
        if !card.isEmpty {
            let result = call("accept", card)
            if result.hasPrefix("!") { fail(result); return }
        }
        let parts = call("info").components(separatedBy:"|")
        guard parts.count == 4, parts[2] == "16", let mtu = Int(parts[3]) else { fail("Invalid profile");return }
        let settings = NEPacketTunnelNetworkSettings(tunnelRemoteAddress:"127.0.0.1")
        let ip = NEIPv4Settings(addresses:[parts[0]],subnetMasks:["255.255.0.0"])
        ip.includedRoutes = [NEIPv4Route(destinationAddress:parts[1],subnetMask:"255.255.0.0")]
        settings.ipv4Settings = ip
        settings.mtu = NSNumber(value:mtu)
        setTunnelNetworkSettings(settings) { error in
            if let error { completionHandler(error);return }
            let result = self.call("start")
            guard result=="started" else { fail(result);return }
            self.lock.lock()
            self.running = true
            self.lock.unlock()
            self.submit()
            self.reader.async {
                var buf = [UInt8](repeating:0,count:1500)
                while self.active {
                    let n = braid_receive(&buf,1500)
                    if n>0 && self.active {
                        self.packetFlow.writePackets([Data(buf.prefix(n))],withProtocols:[NSNumber(value: AF_INET)])
                    }
                }
            }
            completionHandler(nil)
        }
    }
    private func submit() {
        packetFlow.readPackets { [weak self] packets,_ in
            guard let self, self.active else { return }
            for data in packets {
                data.withUnsafeBytes { raw in
                    if let addr = raw.bindMemory(to:UInt8.self).baseAddress { _ = braid_send(addr,data.count) }
                }
            }
            self.submit()
        }
    }
    override func handleAppMessage(_ messageData: Data, completionHandler: ((Data?) -> Void)?) {
        let cmd = String(decoding:messageData, as:UTF8.self)
        let result: String
        if cmd.hasPrefix("channel:") { result = call("channel", String(cmd.dropFirst(8))) }
        else if cmd=="channels" || cmd=="card" { result = call(cmd) }
        else { result = call("status") }
        completionHandler?(Data(result.utf8))
    }
    override func stopTunnel(with reason: NEProviderStopReason, completionHandler: @escaping () -> Void) {
        lock.lock()
        running = false
        lock.unlock()
        _ = call("stop")
        completionHandler()
    }
}
