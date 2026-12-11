#if os(iOS)
    import ImageIO
    import PhotosUI
    import RunodeConnection
    import RunodeProtocol
    import SwiftUI
    import UniformTypeIdentifiers

    /// 一台电脑上的文件页：一级级浏览目录，点文件夹进去，点文件预览（可以改文本）；右上角新建和上传，
    /// 长按一项改名、下载分享、复制路径、移到废纸篓，左滑也能移到废纸篓。传文件的进度在页面底部，可以取消。
    struct FilesScreen: View {
        @Bindable var model: FileBrowserModel
        @State private var naming: Naming?
        @State private var name = ""
        @State private var trashing: FileEntry?
        @State private var previewing: FileEntry?
        @State private var pickedMedia: [PhotosPickerItem] = []
        @State private var showingPhotos = false
        @State private var showingImporter = false
        @Environment(\.appTheme) private var theme

        /// 要用户输名字的事。
        private enum Naming: Hashable {
            case create(isDir: Bool)
            case rename(FileEntry)
        }

        var body: some View {
            List {
                if let listing = model.listing {
                    if let parent = listing.parent {
                        Button {
                            Task { await model.go(to: parent) }
                        } label: {
                            Label("上一级", systemImage: "arrow.turn.left.up")
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                    ForEach(listing.entries) { entry in
                        row(entry)
                    }
                    if listing.truncated {
                        Text("文件太多，只列出了前面的一部分")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }
            }
            .listStyle(.plain)
            .overlay { placeholder }
            .leadingNavigationTitle(title, subtitle: model.listing?.path, subtitleTruncation: .head)
            .toolbar {
                ToolbarItem(placement: .primaryAction) { addMenu }
            }
            .refreshable { await model.load() }
            .task { if model.listing == nil { await model.load() } }
            .safeAreaInset(edge: .bottom) { transferBar }
            .photosPicker(isPresented: $showingPhotos, selection: $pickedMedia, matching: .any(of: [.images, .videos]))
            .onChange(of: pickedMedia) { _, items in
                guard !items.isEmpty else { return }
                pickedMedia = []
                guard let dir = model.listing?.path else { return }
                Task { await upload(items, to: dir) }
            }
            .fileImporter(isPresented: $showingImporter, allowedContentTypes: [.item], allowsMultipleSelection: true) {
                result in
                if case .success(let urls) = result, let dir = model.listing?.path { Task { await upload(urls, to: dir) } }
            }
            .alert(namingTitle, isPresented: Binding(get: { naming != nil }, set: { if !$0 { naming = nil } })) {
                TextField("名字", text: $name)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                Button("取消", role: .cancel) {}
                Button("好") { commitName() }
            }
            .confirmationDialog(
                trashTitle, isPresented: Binding(get: { trashing != nil }, set: { if !$0 { trashing = nil } }),
                titleVisibility: .visible
            ) {
                Button("移到废纸篓", role: .destructive) {
                    if let entry = trashing { Task { await model.trash(entry) } }
                }
            } message: {
                Text("可以在电脑的废纸篓里放回原处。")
            }
            .sheet(item: $previewing) { entry in
                FilePreviewScreen(model: FilePreviewModel(entry: entry, browser: model)) { model.download(entry) }
                    .appTheme(theme)
            }
            .sheet(
                isPresented: Binding(get: { model.shared != nil }, set: { if !$0 { model.finishSharing() } })
            ) {
                if let url = model.shared { ShareSheet(items: [url]) }
            }
            .alert(
                "出错了", isPresented: Binding(get: { model.errorMessage != nil }, set: { if !$0 { model.errorMessage = nil } })
            ) {
                Button("好") {}
            } message: {
                Text(model.errorMessage ?? "")
            }
        }

        private var title: String {
            guard let path = model.listing?.path else { return String(localized: "文件") }
            let name = path.split(whereSeparator: { $0 == "/" || $0 == "\\" }).last.map(String.init)
            return name ?? path
        }

        @ViewBuilder
        private var placeholder: some View {
            if model.listing == nil, model.isLoading {
                ProgressView("正在读取…")
            } else if let listing = model.listing, listing.entries.isEmpty {
                ContentUnavailableView("空文件夹", systemImage: "folder")
            }
        }

        private func row(_ entry: FileEntry) -> some View {
            Button {
                if entry.isDir {
                    Task { await model.go(to: entry.path) }
                } else {
                    previewing = entry
                }
            } label: {
                HStack(spacing: 12) {
                    Image(systemName: entry.isDir ? "folder.fill" : Self.icon(entry.name))
                        .foregroundStyle(entry.isDir ? AnyShapeStyle(.tint) : AnyShapeStyle(.secondary))
                        .frame(width: 24)
                        .accessibilityHidden(true)
                    VStack(alignment: .leading, spacing: 2) {
                        Text(entry.name)
                            .lineLimit(1)
                            .truncationMode(.middle)
                        if let detail = Self.detail(entry) {
                            Text(detail)
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }
                    Spacer(minLength: 0)
                    if entry.isDir {
                        DisclosureChevron()
                    }
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(model.isBusy)
            .trailingSwipeActions {
                Button("移到废纸篓", systemImage: "trash") { trashing = entry }
                    .tint(.red)
            }
            .contextMenu {
                Button("重命名", systemImage: "pencil") {
                    name = entry.name
                    naming = .rename(entry)
                }
                if !entry.isDir {
                    Button("下载并分享", systemImage: "square.and.arrow.down") { model.download(entry) }
                        .disabled(model.transfer != nil)
                }
                Button("复制路径", systemImage: "doc.on.doc") { UIPasteboard.general.string = entry.path }
                Button("移到废纸篓", systemImage: "trash", role: .destructive) { trashing = entry }
            }
        }

        private var addMenu: some View {
            Menu {
                Button("新建文件夹", systemImage: "folder.badge.plus") {
                    name = ""
                    naming = .create(isDir: true)
                }
                Button("新建文件", systemImage: "doc.badge.plus") {
                    name = ""
                    naming = .create(isDir: false)
                }
                Section {
                    Button("上传照片或视频", systemImage: "photo.on.rectangle") { showingPhotos = true }
                    Button("上传文件", systemImage: "square.and.arrow.up") { showingImporter = true }
                }
                .disabled(model.transfer != nil)
            } label: {
                Label("新建", systemImage: "plus")
            }
            .disabled(model.listing == nil || model.isBusy)
        }

        @ViewBuilder
        private var transferBar: some View {
            if let transfer = model.transfer {
                HStack(spacing: 12) {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(
                            transfer.direction == .upload
                                ? String(localized: "正在上传 \(transfer.name)") : String(localized: "正在下载 \(transfer.name)")
                        )
                        .font(.subheadline)
                        .lineLimit(1)
                        .truncationMode(.middle)
                        ProgressView(value: transfer.fraction)
                    }
                    Button("取消", role: .cancel) { model.cancelTransfer() }
                }
                .padding()
                .background(.bar)
            }
        }

        private var namingTitle: String {
            switch naming {
            case .create(isDir: true): String(localized: "新建文件夹")
            case .create(isDir: false): String(localized: "新建文件")
            case .rename: String(localized: "重命名")
            case nil: ""
            }
        }

        private var trashTitle: String {
            String(localized: "把 \(trashing?.name ?? "") 移到电脑的废纸篓？")
        }

        private func commitName() {
            let name = name.trimmingCharacters(in: .whitespaces)
            guard !name.isEmpty, let naming else { return }
            Task {
                switch naming {
                case .create(let isDir): await model.create(name: name, isDir: isDir)
                case .rename(let entry): await model.rename(entry, to: name)
                }
            }
        }

        /// 相册里挑的照片、视频先导出成临时文件再传进 `dir`，传完删掉。
        private func upload(_ items: [PhotosPickerItem], to dir: String) async {
            var files: [URL] = []
            for item in items {
                if let picked = try? await item.loadTransferable(type: PickedFile.self) { files.append(picked.url) }
            }
            if files.count < items.count {
                model.errorMessage = String(localized: "有 \(items.count - files.count) 项读不出来，没有上传")
            }
            if !files.isEmpty { model.upload(files, to: dir, removeAfter: true) }
        }

        /// 文件 App 里挑的文件只在授权期间读得到，先在后台拷成临时文件再传进 `dir`，传完删掉。
        private func upload(_ urls: [URL], to dir: String) async {
            let files = await Task.detached {
                urls.compactMap { url -> URL? in
                    let access = url.startAccessingSecurityScopedResource()
                    defer { if access { url.stopAccessingSecurityScopedResource() } }
                    let copy = PickedFile.temporaryURL(named: url.lastPathComponent)
                    return (try? FileManager.default.copyItem(at: url, to: copy)) != nil ? copy : nil
                }
            }.value
            if files.count < urls.count {
                model.errorMessage = String(localized: "有 \(urls.count - files.count) 项读不出来，没有上传")
            }
            if !files.isEmpty { model.upload(files, to: dir, removeAfter: true) }
        }

        /// 大小和修改时间。
        static func detail(_ entry: FileEntry) -> String? {
            let date = entry.modified?.formatted(date: .abbreviated, time: .shortened)
            if entry.isDir { return date }
            let size = ByteCountFormatter.string(fromByteCount: Int64(clamping: entry.size), countStyle: .file)
            return [size, date].compactMap { $0 }.joined(separator: " · ")
        }

        static func icon(_ name: String) -> String {
            if FilePreviewModel.isImage(name) { return "photo" }
            guard let type = UTType(filenameExtension: (name as NSString).pathExtension) else { return "doc" }
            if type.conforms(to: .movie) { return "film" }
            if type.conforms(to: .audio) { return "music.note" }
            if type.conforms(to: .archive) { return "doc.zipper" }
            if type.conforms(to: .sourceCode) || type.conforms(to: .text) { return "doc.text" }
            return "doc"
        }
    }

    /// 相册里挑的一项，拷进自己的临时目录、保留原来的文件名：系统交来的文件在导入的闭包返回后就删了。
    private struct PickedFile: Transferable {
        let url: URL

        static var transferRepresentation: some TransferRepresentation {
            FileRepresentation(importedContentType: .item) { received in
                let copy = temporaryURL(named: received.file.lastPathComponent)
                try FileManager.default.copyItem(at: received.file, to: copy)
                return PickedFile(url: copy)
            }
        }

        /// 临时目录里新建的一个子目录下的 `name`，同名的几项各放各的。
        static func temporaryURL(named name: String) -> URL {
            let folder = FileManager.default.temporaryDirectory.appending(path: "uploads/\(UUID().uuidString)")
            try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            return folder.appending(path: name)
        }
    }

    /// 系统的分享面板。
    private struct ShareSheet: UIViewControllerRepresentable {
        let items: [Any]

        func makeUIViewController(context: Context) -> UIActivityViewController {
            UIActivityViewController(activityItems: items, applicationActivities: nil)
        }

        func updateUIViewController(_ controller: UIActivityViewController, context: Context) {}
    }

    /// 预览一个文件：图片、文本，别的只能下载。读全了的文本可以改，改完存回电脑。
    struct FilePreviewScreen: View {
        @State var model: FilePreviewModel
        let onDownload: () -> Void
        @State private var editing = false
        @State private var draft = ""
        /// 缩小后解出来的图；`imageDecoded` 为真而它为空时是解不出来。
        @State private var image: UIImage?
        @State private var imageDecoded = false
        @Environment(\.dismiss) private var dismiss

        init(model: FilePreviewModel, onDownload: @escaping () -> Void) {
            _model = State(initialValue: model)
            self.onDownload = onDownload
        }

        var body: some View {
            NavigationStack {
                content
                    .navigationTitle(model.entry.name)
                    .navigationBarTitleDisplayMode(.inline)
                    .toolbar { toolbar }
                    .task { await model.load() }
                    .interactiveDismissDisabled(editing)
                    .alert(
                        "文件在电脑上被改过了", isPresented: $model.conflict
                    ) {
                        Button("覆盖", role: .destructive) {
                            Task { if await model.save(draft, overwrite: true) { editing = false } }
                        }
                        Button("取消", role: .cancel) {}
                    } message: {
                        Text("打开以后电脑上有人改了这个文件。覆盖会丢掉那些改动。")
                    }
                    .alert(
                        "出错了",
                        isPresented: Binding(get: { model.errorMessage != nil }, set: { if !$0 { model.errorMessage = nil } })
                    ) {
                        Button("好") {}
                    } message: {
                        Text(model.errorMessage ?? "")
                    }
            }
        }

        @ViewBuilder
        private var content: some View {
            switch model.content {
            case .loading:
                ProgressView("正在读取…")
            case .image(let data):
                if let image {
                    // 大图缩到放得下，小图不放大。
                    Image(uiImage: image)
                        .resizable()
                        .scaledToFit()
                        .frame(maxWidth: image.size.width, maxHeight: image.size.height)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .padding()
                        .accessibilityLabel(model.entry.name)
                } else if imageDecoded {
                    unavailable
                } else {
                    ProgressView("正在读取…").task {
                        image = await Task.detached { Self.thumbnail(data) }.value
                        imageDecoded = true
                    }
                }
            case .text(let text, let whole):
                if editing {
                    TextEditor(text: $draft)
                        .font(.system(.footnote, design: .monospaced))
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                } else {
                    ScrollView([.vertical, .horizontal]) {
                        VStack(alignment: .leading, spacing: 8) {
                            Text(text)
                                .font(.system(.footnote, design: .monospaced))
                                .textSelection(.enabled)
                                .fixedSize()
                            if !whole {
                                Text("文件太大，只显示了开头，不能编辑")
                                    .font(.footnote)
                                    .foregroundStyle(.secondary)
                            }
                        }
                        .padding()
                    }
                }
            case .binary:
                unavailable
            case .failed(let message):
                ContentUnavailableView("读不出来", systemImage: "exclamationmark.triangle", description: Text(message))
            }
        }

        /// 解出预览用的图，长边缩到不超过 4096 像素：原尺寸的大图解出来占的内存太多。解不出来时为空。
        nonisolated static func thumbnail(_ data: Data) -> UIImage? {
            guard let source = CGImageSourceCreateWithData(data as CFData, nil) else { return nil }
            let options: [CFString: Any] = [
                kCGImageSourceCreateThumbnailFromImageAlways: true,
                kCGImageSourceCreateThumbnailWithTransform: true,
                kCGImageSourceThumbnailMaxPixelSize: 4096,
            ]
            return CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary).map { UIImage(cgImage: $0) }
        }

        private var unavailable: some View {
            ContentUnavailableView {
                Label("不能预览这个文件", systemImage: "doc")
            } description: {
                Text("可以下载到手机，再用别的 app 打开。")
            } actions: {
                Button("下载并分享") {
                    dismiss()
                    onDownload()
                }
            }
        }

        @ToolbarContentBuilder
        private var toolbar: some ToolbarContent {
            if editing {
                ToolbarItem(placement: .cancellationAction) {
                    Button("取消") { editing = false }
                }
                ToolbarItem(placement: .confirmationAction) {
                    if model.isSaving {
                        ProgressView()
                    } else {
                        Button("存储") {
                            Task { if await model.save(draft) { editing = false } }
                        }
                    }
                }
            } else {
                ToolbarItem(placement: .cancellationAction) {
                    Button("完成") { dismiss() }
                }
                if model.isEditable, case .text(let text, _) = model.content {
                    ToolbarItem(placement: .primaryAction) {
                        Button("编辑") {
                            draft = text
                            editing = true
                        }
                    }
                }
            }
        }
    }
#endif
