import SwiftUI
import CoreImage.CIFilterBuiltins
import UIKit
import NetworkExtension

@main struct BraidApp: App {
    var body: some Scene { WindowGroup { NetworkView() } }
}

struct NetworkView: View {
    @State private var manager: NETunnelProviderManager?
    @State private var active = false
    @State private var peer = ""
    @State private var status = "未连接"
    @State private var channel = ""
    @State private var enabled = ""
    @State private var error = ""

    @State private var card = ""
    @State private var showCode = false
    @State private var copied = false
    @State private var confirming = false
    @State private var savedPeer = ""
    @State private var starting = false
    @State private var online = false
    @State private var notice = ""
    private let teal = Color(red: 0.04, green: 0.49, blue: 0.43)
    private var input: String { peer.trimmingCharacters(in: .whitespacesAndNewlines) }

    private func qr(_ value: String) -> UIImage? {
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data(value.utf8)
        filter.correctionLevel = "M"
        guard let raw = filter.outputImage else { return nil }
        let image = raw.transformed(by: CGAffineTransform(scaleX: 8, y: 8))
        guard let cg = CIContext().createCGImage(image, from: image.extent) else { return nil }
        return UIImage(cgImage: cg)
    }

    private var deviceCode: some View {
        NavigationStack {
            VStack(spacing: 20) {
                if let image = qr(card) {
                    Image(uiImage: image).interpolation(.none).resizable().scaledToFit()
                        .padding(24).background(.white, in: RoundedRectangle(cornerRadius: 18))
                        .frame(maxWidth: 340).accessibilityLabel("本机配对二维码")
                }
                Text("请让对方识别此码，再导入对方的设备卡片。只与信任的设备交换。")
                    .font(.callout).foregroundStyle(.secondary)
                Button {
                    UIPasteboard.general.string = card
                    copied = true
                } label: {
                    Label(copied ? "已复制" : "复制设备卡片", systemImage: copied ? "checkmark" : "doc.on.doc")
                }.buttonStyle(.borderedProminent)
            }.padding(24).navigationTitle("本机设备码").navigationBarTitleDisplayMode(.inline)
                .toolbar { Button("完成") { showCode = false } }
        }.tint(teal)
    }

    private func connect() {
        if active || input.isEmpty || input == savedPeer {
            Task { await toggle() }
        } else if input.hasPrefix("braid3:") && input.utf8.count < 4096 {
            confirming = true
        } else {
            error = "请粘贴完整的 braid3 设备卡片"
        }
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    VStack(spacing: 14) {
                        Image(systemName: "point.3.connected.trianglepath.dotted")
                            .font(.system(size: 34, weight: .medium)).foregroundStyle(teal)
                            .frame(width: 70,height: 70).background(teal.opacity(0.10),in: Circle())
                        Text(online ? "虚拟网络已启动" : status).font(.title3.bold())
                        if online {
                            Text(String(status.prefix { !$0.isNewline })).font(.subheadline)
                                .foregroundStyle(.secondary).monospacedDigit()
                        }
                        Button(action: connect) {
                            Text(active ? "断开连接" : "连接网络").frame(maxWidth: .infinity).padding(.vertical,5)
                        }.buttonStyle(.borderedProminent).disabled(manager == nil || starting)
                    }.frame(maxWidth: .infinity).padding(.vertical,12)
                } footer: {
                    Text("仅接管 Braid 虚拟网段。设备是否可达以实际回包为准。")
                }
                if !error.isEmpty { Text(error).foregroundStyle(.red) }
                Section("设备") {
                    Button { copied = false; message("card") } label: {
                        Label("显示本机设备码", systemImage: "qrcode")
                    }.disabled(!online)
                    TextField("粘贴对方的 braid3 卡片",text:$peer)
                        .textInputAutocapitalization(.never).autocorrectionDisabled().disabled(active || starting)
                    if !active && !input.isEmpty && input != savedPeer {
                        Button("确认设备并连接", action: connect).disabled(manager == nil || starting)
                    }
                    Text("连接后显示本机码。断开后粘贴对方卡片，核对后重新连接。")
                        .font(.footnote).foregroundStyle(.secondary)
                }
                if online {
                    Section("连接质量") {
                        ForEach(status.components(separatedBy: "\n").dropFirst().map { $0 }, id: \.self) { line in
                            Text(line).font(.subheadline).monospacedDigit()
                        }
                    }
                }
                Section {
                    DisclosureGroup("增强连接") {
                        Text(enabled.isEmpty ? "连接后可配置通道" : enabled)
                        SecureField("通道名:配置 或 通道名:off",text:$channel)
                            .textInputAutocapitalization(.never).autocorrectionDisabled()
                        Button("保存通道"){ message("channel:"+channel); channel="" }
                            .disabled(!online || channel.isEmpty)
                        if !notice.isEmpty { Text(notice).font(.footnote) }
                    }
                } footer: {
                    Text("第三方通道可选。连接会探测 STUN，配对后可能使用公共 DERP 中继。")
                }
            }.navigationTitle("Braid")
                .sheet(isPresented: $showCode) { deviceCode }
                .alert("信任这台设备？", isPresented: $confirming) {
                    Button("取消", role: .cancel) {}
                    Button("确认并连接") { Task { await toggle() } }
                } message: {
                    Text("请通过可信渠道核对卡片末尾的签名片段 " + String(input.suffix(16)) + "。连接时会验证完整签名。")
                }
        }.tint(teal).task {
            do {
                let all = try await NETunnelProviderManager.loadAllFromPreferences()
                let m = all.first { ($0.protocolConfiguration as? NETunnelProviderProtocol)?.providerBundleIdentifier == "org.braidmesh.app.Tunnel" } ?? NETunnelProviderManager()
                manager = m
                peer = (m.protocolConfiguration as? NETunnelProviderProtocol)?.providerConfiguration?["peer"] as? String ?? ""
                savedPeer = peer
                while !Task.isCancelled {
                    online = m.connection.status == .connected
                    switch m.connection.status {
                    case .connected: active = true; message("status");message("channels")
                    case .connecting,.reasserting: active = true;status = "正在连接"
                    case .disconnecting: active = true;status = "正在断开"
                    default: active = false;status = "未连接"
                    }
                    try await Task.sleep(nanoseconds:2_000_000_000)
                }
            } catch is CancellationError { return } catch { self.error = error.localizedDescription }
        }
    }
    func toggle() async {
        guard let m = manager else {return}
        if active {m.connection.stopVPNTunnel();return}
        starting = true
        defer { starting = false }
        error = ""
        let p = NETunnelProviderProtocol()
        p.providerBundleIdentifier = "org.braidmesh.app.Tunnel"
        p.serverAddress = "Braid"
        p.providerConfiguration = ["peer":peer.trimmingCharacters(in:.whitespacesAndNewlines)]
        m.protocolConfiguration = p
        m.localizedDescription = "Braid"
        m.isEnabled = true
        do {
            try await m.saveToPreferences()
            try await m.loadFromPreferences()
            try m.connection.startVPNTunnel()
            active = true
            status = "正在连接"
        } catch {self.error = error.localizedDescription}
    }
    func message(_ op:String) {
        do {
            try (manager?.connection as? NETunnelProviderSession)?.sendProviderMessage(Data(op.utf8)) { data in
                guard let data else {return}
                let value = String(decoding:data,as:UTF8.self)
                DispatchQueue.main.async {
                    guard online else { return }
                    if value.hasPrefix("!") { error = String(value.dropFirst()) }
                    else if op=="status" {status = value; savedPeer = input}
                    else if op=="channels" {enabled = value}
                    else if op=="card" && value.hasPrefix("braid3:") {card = value; showCode = true}
                    else if op.hasPrefix("channel:") {notice = value}
                    else {error = value}
                }
            }
        }catch{self.error = error.localizedDescription}
    }
}
