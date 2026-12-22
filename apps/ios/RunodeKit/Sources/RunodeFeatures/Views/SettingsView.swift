#if os(iOS)
    import RunodeConnection
    import RunodeSpeech
    import RunodeTerminal
    import SwiftUI

    /// 设置页：外观、终端、语音输入、通知、配对过的电脑、报给电脑的设备名，以及版本和开源许可。开关、选择器要系统的
    /// 行样式，所以用分组的 `Form`，不用自己画的卡片列表。改了马上生效、马上存（`SettingsModel`）。
    struct SettingsView: View {
        let app: AppModel
        @Bindable var settings: SettingsModel
        @Bindable var machines: MachineListModel
        @Environment(\.dismiss) private var dismiss
        /// 界面语言不在 `SettingsModel` 里，存取经 `AppLocalization`，重新打开 App 才换。
        @State private var language = AppLocalization.stored()

        var body: some View {
            NavigationStack {
                Form {
                    appearanceSection
                    terminalSection
                    DictationSection(dictation: app.dictation, settings: settings)
                    alertSection
                    machineSection
                    deviceSection
                    aboutSection
                }
                .themedForm()
                .navigationTitle("设置")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .confirmationAction) {
                        Button("完成") { dismiss() }
                    }
                }
                .navigationDestination(for: UUID.self) { id in
                    MachineSettingsView(app: app, machines: machines, id: id)
                }
            }
            // 设置页盖着首页，首页的提示弹不出来：电脑改名、删除出的错在这里说。
            .errorAlert($machines.errorMessage)
        }

        // MARK: 外观

        private var appearanceSection: some View {
            Section {
                Picker("主题", selection: $settings.preferences.appearance) {
                    Text("跟随电脑").tag(AppAppearance.computer)
                    Text("浅色").tag(AppAppearance.light)
                    Text("深色").tag(AppAppearance.dark)
                    Text("跟随系统").tag(AppAppearance.system)
                }
                Picker("语言", selection: $language) {
                    Text("跟随系统").tag(AppLanguage.system)
                    Text("English").tag(AppLanguage.en)
                    Text("简体中文").tag(AppLanguage.zhHans)
                    Text("繁體中文").tag(AppLanguage.zhHant)
                }
            } header: {
                Text("外观")
            } footer: {
                VStack(alignment: .leading, spacing: 4) {
                    Text("跟随电脑时用电脑上终端的配色，几台电脑不一样时用上次打开的终端所在的那台；终端本身总按各自会话的配色显示。")
                    if AppLocalization.needsRelaunch(for: language) {
                        Text("重新打开 Runode 后换成所选的语言。")
                    }
                }
            }
            .themedRows()
            .onChange(of: language) { _, language in
                AppLocalization.store(language)
            }
        }

        // MARK: 终端

        private var terminalSection: some View {
            Section {
                Picker("默认尺寸", selection: $settings.preferences.defaultSize) {
                    ForEach(SizePreference.allCases, id: \.self) { preference in
                        Text(Presentation.sizePreference(preference)).tag(preference)
                    }
                }
                // 主题的强调色是前景色，开关打开时底和圆钮一样白，看不出开着，开关用系统的绿色。
                Toggle("字号跟随系统", isOn: followsSystemFont)
                    .tint(.green)
                if let size = settings.preferences.fontSize {
                    Stepper(value: fontSize, in: AppPreferences.fontSizes, step: 1) {
                        LabeledContent("字号", value: String(localized: "\(Int(size)) 点"))
                    }
                    Text("ls -la ~/projects")
                        .font(.system(size: size, design: .monospaced))
                        .lineLimit(1)
                        .minimumScaleFactor(0.5)
                        .accessibilityLabel("字号预览")
                }
                Toggle("响铃时震动", isOn: $settings.preferences.bellHaptics)
                    .tint(.green)
            } header: {
                Text("终端")
            } footer: {
                Text("默认尺寸用在新打开的终端上，终端页右上角还能临时换。「自动」在电脑上没有窗口显示这个终端时适配手机，有时跟随电脑。")
            }
            .themedRows()
        }

        private var followsSystemFont: Binding<Bool> {
            Binding(
                get: { settings.preferences.fontSize == nil },
                set: { follows in
                    // 关掉跟随时从系统现在给的字号开始调。
                    settings.setFontSize(follows ? nil : Double(TerminalView.defaultFontSize))
                })
        }

        private var fontSize: Binding<Double> {
            Binding(
                get: { settings.preferences.fontSize ?? Double(TerminalView.defaultFontSize) },
                set: { settings.setFontSize($0) })
        }

        // MARK: 通知

        private var alertSection: some View {
            Section {
                Toggle("agent 问你问题时通知我", isOn: $settings.preferences.alertsBlockedAgents)
                    .tint(.green)
                if settings.preferences.alertsBlockedAgents {
                    if !app.push.systemAllowed {
                        Button {
                            if let url = URL(string: UIApplication.openNotificationSettingsURLString) {
                                UIApplication.shared.open(url)
                            }
                        } label: {
                            Label("系统设置里关掉了 Runode 的通知，打开后才能提醒", systemImage: "exclamationmark.triangle")
                                .foregroundStyle(.orange)
                        }
                    } else if let error = app.push.tokenError {
                        Label("拿不到推送用的设备标识：\(error)", systemImage: "exclamationmark.triangle")
                            .foregroundStyle(.orange)
                    }
                    ForEach(machines.machines) { machine in
                        if let problem = Self.pushProblem(app.push.statuses[machine.id]) {
                            LabeledContent(machine.name) {
                                Text(problem)
                                    .font(.footnote)
                                    .foregroundStyle(.secondary)
                            }
                        }
                    }
                }
            } header: {
                Text("通知")
            } footer: {
                Text("agent 停下来等你回答时，电脑会经 Apple 的推送服务给你发通知，Runode 不用开着；屏幕上的问题文字也会经推送服务转达。")
            }
            .themedRows()
        }

        /// 一台电脑上登记推送没办成的原因；办成了、还没结果时为空。
        static func pushProblem(_ status: PushRegistration.Status?) -> String? {
            switch status {
            case .failed(let reason): String(localized: "登记推送失败：\(reason)")
            case .registered, nil: nil
            }
        }

        // MARK: 电脑

        private var machineSection: some View {
            Section("电脑") {
                ForEach(machines.machines) { machine in
                    NavigationLink(value: machine.id) {
                        MachineRow(machine: machine, state: app.sessionList(for: machine.id)?.linkState ?? .idle)
                    }
                }
                Button {
                    app.pairsAfterSettings = true
                    dismiss()
                } label: {
                    Label("配对新电脑", systemImage: "qrcode.viewfinder")
                }
            }
            .themedRows()
        }

        // MARK: 本机

        private var deviceSection: some View {
            Section {
                DeviceNameField(settings: settings)
            } header: {
                Text("这部手机")
            } footer: {
                Text("电脑上提到这部手机时用这个名字，比如终端尺寸由谁决定。下次连上电脑时生效；电脑上已配对设备列表里的名字是配对时的，重新配对后才会更新。留空用系统的名字。")
            }
            .themedRows()
        }

        // MARK: 关于

        private var aboutSection: some View {
            Section {
                LabeledContent("版本", value: Self.version)
            } header: {
                Text("关于")
            }
            .themedRows()
        }

        /// 「0.1.0（1）」：营销版本号和构建号。
        static var version: String {
            let info = Bundle.main.infoDictionary
            let short = info?["CFBundleShortVersionString"] as? String ?? "—"
            guard let build = info?["CFBundleVersion"] as? String else { return short }
            return "\(short)（\(build)）"
        }
    }

    /// 设备名的输入框：打字时先放在本地，按完成或离开输入框时才存，免得每打一个字都存一次、都转给
    /// 各台电脑的连接。
    private struct DeviceNameField: View {
        @Bindable var settings: SettingsModel
        @State private var text = ""
        @FocusState private var focused: Bool

        var body: some View {
            TextField(
                settings.systemDeviceName, text: $text,
                prompt: Text(settings.systemDeviceName).foregroundStyle(Color.secondary)
            )
                .focused($focused)
                .submitLabel(.done)
                .autocorrectionDisabled()
                .onAppear { text = settings.preferences.deviceName ?? "" }
                .onSubmit(commit)
                .onChange(of: focused) { _, isFocused in
                    if !isFocused { commit() }
                }
                .onDisappear(perform: commit)
                .accessibilityLabel("设备名")
        }

        private func commit() {
            settings.setDeviceName(text)
            text = settings.preferences.deviceName ?? ""
        }
    }

    /// 设置里的一台电脑：名字和连接状态。
    private struct MachineRow: View {
        let machine: MachineRecord
        let state: LinkState

        var body: some View {
            VStack(alignment: .leading, spacing: 2) {
                Text(machine.name)
                Text(Presentation.linkState(state, shownName: machine.name))
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
            .accessibilityElement(children: .combine)
        }
    }

    /// 一台电脑的详情：改名、看配对信息、删除。
    private struct MachineSettingsView: View {
        let app: AppModel
        @Bindable var machines: MachineListModel
        let id: UUID
        @State private var name = ""
        @FocusState private var naming: Bool
        @State private var confirmingDelete = false
        @Environment(\.dismiss) private var dismiss

        var body: some View {
            Group {
                if let machine = machines.machine(id) {
                    form(machine)
                } else {
                    ContentUnavailableView("这台电脑已经删掉了", systemImage: "laptopcomputer.slash")
                }
            }
            .themedForm()
            .navigationTitle(machines.machine(id)?.name ?? String(localized: "电脑"))
            .navigationBarTitleDisplayMode(.inline)
        }

        private func form(_ machine: MachineRecord) -> some View {
            Form {
                Section {
                    TextField(
                        machine.hostName, text: $name,
                        prompt: Text(machine.hostName).foregroundStyle(Color.secondary)
                    )
                        .focused($naming)
                        .submitLabel(.done)
                        .autocorrectionDisabled()
                        .onAppear { name = machine.name }
                        // 按完成也会离开输入框。
                        .onChange(of: naming) { _, isNaming in
                            if !isNaming { rename(machine) }
                        }
                        .onDisappear { rename(machine) }
                        .accessibilityLabel("名字")
                } header: {
                    Text("名字")
                } footer: {
                    Text("只改这部手机上显示的名字。")
                }
                .themedRows()
                Section("配对信息") {
                    LabeledContent("电脑名", value: machine.hostName)
                    LabeledContent("配对时间", value: machine.pairedAt.formatted(date: .abbreviated, time: .shortened))
                    if let address = machine.lastAddress {
                        LabeledContent("上次的地址", value: "\(address):\(machine.port)")
                    }
                    LabeledContent("设备编号") {
                        Text(machine.deviceId)
                            .font(.footnote.monospaced())
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .textSelection(.enabled)
                    }
                    LabeledContent("证书指纹") {
                        Text(machine.fingerprint.description)
                            .font(.footnote.monospaced())
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .textSelection(.enabled)
                    }
                }
                .themedRows()
                Section {
                    Button("删除这台电脑", role: .destructive) { confirmingDelete = true }
                        // 挂在按钮上，确认框的气泡才指着它。
                        .confirmationDialog("删除这台电脑？", isPresented: $confirmingDelete, titleVisibility: .visible) {
                            Button("删除", role: .destructive) {
                                Task {
                                    await machines.delete(id)
                                    dismiss()
                                }
                            }
                        } message: {
                            // 连着时删除前先请电脑解除配对（`AppModel.leave`）；没连着时等它再连上。
                            if app.sessionList(for: id)?.linkState.isConnected != true {
                                Text("现在没连着这台电脑：等它下次连上再撤销它上面的配对记录，在那之前它的 agent 等回答时可能还会推送到这部手机。也可以在那台电脑上 Runode 的「配对设备」页里撤销。")
                            }
                        }
                } footer: {
                    Text("会删掉这部手机上为它保存的设备密钥，以后要重新扫码配对。连着这台电脑时，它上面的配对记录一起撤销。")
                }
                .themedRows()
            }
        }

        private func rename(_ machine: MachineRecord) {
            let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty, trimmed != machine.name else {
                name = machine.name
                return
            }
            Task {
                await machines.rename(id, to: trimmed)
                // 没改成时输入框退回原来的名字，和标题对得上。
                name = machines.machine(id)?.name ?? name
            }
        }
    }

    /// 设置页的语音输入：在哪里识别，手机上的模型下没下（下载、进度、删除）。
    private struct DictationSection: View {
        let dictation: DictationModel
        @Bindable var settings: SettingsModel

        var body: some View {
            Section {
                Picker("识别", selection: $settings.preferences.dictationSource) {
                    Text("在手机上").tag(DictationSource.phone)
                    Text("交给电脑").tag(DictationSource.computer)
                }
                modelRow
            } header: {
                Text("语音输入")
            } footer: {
                Text("终端页键盘上方的麦克风键按住说话，松开后把文字打进终端；点一下则一直录到再点一次。在手机上识别不用联网，手机上还没下载模型时交给电脑；交给电脑时用电脑设置里的模型。")
            }
            .themedRows()
        }

        @ViewBuilder
        private var modelRow: some View {
            let size = SpeechModels.downloadSize.formatted(.byteCount(style: .file))
            switch dictation.download {
            case .running(let done):
                let percent = (Double(done) / Double(SpeechModels.downloadSize))
                    .formatted(.percent.precision(.fractionLength(0)).rounded(rule: .down))
                LabeledContent("手机上的模型") {
                    HStack {
                        ProgressView(value: Double(done), total: Double(SpeechModels.downloadSize))
                            .frame(maxWidth: 100)
                        Button("取消") { dictation.cancelDownload() }
                    }
                }
                .accessibilityValue(String(localized: "正在下载，\(percent)"))
            case .idle where dictation.installed:
                LabeledContent("手机上的模型", value: String(localized: "已下载，\(size)"))
                Button("删除手机上的模型", role: .destructive) { dictation.remove() }
            case .idle, .failed:
                LabeledContent("手机上的模型", value: String(localized: "未下载，约 \(size)"))
                Button("下载", systemImage: "arrow.down.circle") { dictation.startDownload() }
                if case .failed(let message) = dictation.download {
                    Label(message, systemImage: "exclamationmark.triangle")
                        .foregroundStyle(.orange)
                }
            }
        }
    }
#endif
