#if os(iOS)
    import RunodeProtocol
    import SwiftUI

    extension PairingModel: Identifiable {}

    /// App 的根视图：首页，往里是一台电脑的会话列表和终端页。
    public struct RootView: View {
        @Bindable var app: AppModel
        @Environment(\.scenePhase) private var scenePhase
        @Environment(\.colorScheme) private var colorScheme

        public init(app: AppModel) {
            self.app = app
        }

        public var body: some View {
            let theme = app.theme(systemIsDark: colorScheme == .dark)
            NavigationStack(path: $app.path) {
                HomeView(app: app, machines: app.machineList)
                .navigationDestination(for: Route.self) { route in
                    destination(for: route)
                }
            }
            .sheet(isPresented: $app.showingSettings, onDismiss: app.settingsDismissed) {
                // 菜单式的 Picker 不跟着 tint 变，开着设置页换主题时值的字色停在旧主题上，所以换主题就重建。
                SettingsView(app: app, settings: app.settings, machines: app.machineList)
                    .appTheme(theme)
                    .id(theme)
            }
            .fullScreenCover(item: $app.pairing) { model in
                PairingView(model: model, settings: app.settings, theme: theme) { machine in
                    app.pairing = nil
                    if let machine {
                        app.path = [.machine(machine.id)]
                    }
                }
                .appTheme(theme)
            }
            .onChange(of: scenePhase) { _, phase in
                app.setActive(phase != .background)
            }
            .onOpenURL { url in
                app.open(url: url)
            }
            // 按设置里的主题上色。弹出的页面各自再套一次，深浅模式才跟着变。
            .appTheme(theme)
            .environment(\.followsSystemColorScheme, app.settings.preferences.appearance == .system)
        }

        @ViewBuilder
        private func destination(for route: Route) -> some View {
            switch route {
            case .machine(let id):
                if let model = app.sessionList(for: id) {
                    SessionListView(
                        model: model,
                        onOpen: { session in app.openTerminal(machine: id, session: session) },
                        onOpenGit: { session in app.openGit(machine: id, session: session) },
                        onOpenScreen: app.canOpenScreen ? { app.openScreen(machine: id) } : nil,
                        onOpenFiles: app.canOpenFiles ? { dir in app.openFiles(machine: id, dir: dir) } : nil,
                        fontSize: app.settings.preferences.fontSize)
                } else {
                    ContentUnavailableView("找不到这台电脑", systemImage: "desktopcomputer.trianglebadge.exclamationmark")
                }
            case .terminal(let machine, let entry):
                let session = app.shownSession(machine: machine, session: entry)
                if let model = app.terminal(machine: machine, session: session) {
                    TerminalScreen(
                        model: model, preferences: app.settings.preferences,
                        onOpenGit: { app.openGit(machine: machine, session: session) },
                        onOpenFiles: app.canOpenFiles
                            ? {
                                let dir = app.sessionList(for: machine)?.session(session)?.meta.cwd
                                app.openFiles(machine: machine, dir: dir)
                            } : nil,
                        onSelectPane: { id in
                            // 同一个标签里的分屏是平级的，原地换掉，底栏这些不跟着播动画。
                            var transaction = Transaction()
                            transaction.disablesAnimations = true
                            withTransaction(transaction) { app.switchTerminal(machine: machine, to: id) }
                        },
                        onPaneEnded: { mates in
                            var transaction = Transaction()
                            transaction.disablesAnimations = true
                            return withTransaction(transaction) {
                                app.leaveEndedPane(machine: machine, session: session, tabMates: mates)
                            }
                        },
                        sessions: app.sessionList(for: machine),
                        dictation: app.dictation, mediaSend: app.mediaSend, machine: app.machineList.machine(machine),
                        onOpenSettings: { app.showingSettings = true })
                } else {
                    ContentUnavailableView("找不到这个终端", systemImage: "terminal")
                }
            case .git(let machine, let session):
                if let model = app.git(machine: machine, session: session) {
                    GitScreen(model: model)
                } else {
                    ContentUnavailableView("找不到这个终端", systemImage: "terminal")
                }
            case .screen(let machine):
                if let model = app.screen(machine: machine) {
                    RemoteDesktopScreen(model: model)
                } else {
                    ContentUnavailableView("找不到这台电脑", systemImage: "desktopcomputer.trianglebadge.exclamationmark")
                }
            case .files(let machine, let dir):
                if let model = app.fileBrowser(machine: machine, dir: dir) {
                    FilesScreen(model: model)
                } else {
                    ContentUnavailableView("找不到这台电脑", systemImage: "desktopcomputer.trianglebadge.exclamationmark")
                }
            }
        }
    }
#endif
