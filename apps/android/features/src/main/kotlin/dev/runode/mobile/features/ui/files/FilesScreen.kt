package dev.runode.mobile.features.ui.files

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.net.Uri
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import android.text.format.DateUtils
import android.text.format.Formatter
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.runode.mobile.features.R
import dev.runode.mobile.features.model.FileBrowserModel
import dev.runode.mobile.features.model.FilePreviewModel
import dev.runode.mobile.features.model.UploadItem
import dev.runode.mobile.features.ui.theme.resolve
import dev.runode.mobile.features.ui.AppIcons
import dev.runode.mobile.features.ui.CircleIconButton
import dev.runode.mobile.features.ui.ConfirmDialog
import dev.runode.mobile.features.ui.DisclosureChevron
import dev.runode.mobile.features.ui.EmptyState
import dev.runode.mobile.features.ui.ErrorDialog
import dev.runode.mobile.features.ui.LeadingTitle
import dev.runode.mobile.features.ui.LoadingState
import dev.runode.mobile.features.ui.ScreenPadding
import dev.runode.mobile.features.ui.TopBar
import dev.runode.mobile.features.ui.theme.Type
import dev.runode.mobile.features.ui.theme.themeColors
import dev.runode.mobile.protocol.FileEntry
import java.io.File
import java.util.UUID
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** 要用户输名字的事：新建文件夹、新建文件，或者给 [entry] 改名。 */
private sealed class Naming {
    data class Create(val isDir: Boolean) : Naming()

    data class Rename(val entry: FileEntry) : Naming()
}

/**
 * 一台电脑上的文件页：一级级浏览目录，点文件夹进去，点文件预览（可以改文本）；右上角回上一级、新建和上传，长按一项改名、存到手机、
 * 复制路径、移到废纸篓。传文件的进度在页面底部，可以取消。
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun FilesScreen(model: FileBrowserModel, onBack: () -> Unit) {
    val colors = themeColors
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var previewing by remember { mutableStateOf<FileEntry?>(null) }
    var naming by remember { mutableStateOf<Naming?>(null) }
    var trashing by remember { mutableStateOf<FileEntry?>(null) }
    var downloading by remember { mutableStateOf<FileEntry?>(null) }
    var refreshing by remember { mutableStateOf(false) }
    val listing = model.listing
    LaunchedEffect(model) { if (model.listing == null) model.load() }

    fun upload(uris: List<Uri>) {
        val dir = model.listing?.path
        if (uris.isEmpty() || dir == null) return
        scope.launch { model.upload(withContext(Dispatchers.IO) { uris.mapNotNull { copyToCache(context, it) } }, dir) }
    }
    val photos = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia()) { upload(it) }
    val documents = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { upload(it) }
    val saver = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/octet-stream")) { uri ->
        val entry = downloading
        downloading = null
        if (uri == null || entry == null) return@rememberLauncherForActivityResult
        val resolver = context.contentResolver
        resolver.openOutputStream(uri)?.let { model.download(entry, it) { DocumentsContract.deleteDocument(resolver, uri) } }
    }
    val save = { entry: FileEntry ->
        downloading = entry
        saver.launch(entry.name)
    }
    val preview = previewing
    if (preview != null) {
        BackHandler { previewing = null }
        FilePreviewScreen(
            remember(preview) { FilePreviewModel(preview, model) },
            canSave = model.transfer == null,
            onSave = {
                previewing = null
                save(preview)
            },
        ) { previewing = null }
        return
    }

    Column(Modifier.fillMaxSize().background(colors.page)) {
        TopBar(
            onBack = onBack,
            actions = {
                if (listing?.parent != null) {
                    CircleIconButton(AppIcons.parentFolder, stringResource(R.string.files_up), { model.open(listing.parent) })
                }
                AddMenu(
                    enabled = listing != null && !model.isBusy,
                    canUpload = model.transfer == null,
                    onCreate = { naming = Naming.Create(it) },
                    onPhotos = {
                        photos.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageAndVideo))
                    },
                    onDocuments = { documents.launch(arrayOf("*/*")) },
                )
            },
        ) {
            LeadingTitle(listing?.path?.let(::lastSegment) ?: stringResource(R.string.files), listing?.path)
        }
        PullToRefreshBox(
            isRefreshing = refreshing,
            onRefresh = {
                scope.launch {
                    refreshing = true
                    model.go(model.listing?.path)
                    refreshing = false
                }
            },
            modifier = Modifier.weight(1f).fillMaxWidth(),
        ) {
            when {
                listing == null && model.isLoading ->
                    LoadingState(stringResource(R.string.files_loading), Modifier.align(Alignment.Center))
                listing != null && listing.entries.isEmpty() ->
                    EmptyState(stringResource(R.string.files_empty), modifier = Modifier.align(Alignment.Center))
            }
            LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(vertical = 4.dp)) {
                if (listing != null) {
                    items(listing.entries, key = { it.path }) { entry ->
                        EntryRow(
                            entry,
                            enabled = !model.isBusy,
                            canDownload = model.transfer == null,
                            onOpen = { if (entry.isDir) model.open(entry.path) else previewing = entry },
                            onRename = { naming = Naming.Rename(entry) },
                            onSave = { save(entry) },
                            onCopyPath = {
                                context.getSystemService(ClipboardManager::class.java)
                                    ?.setPrimaryClip(ClipData.newPlainText(entry.name, entry.path))
                            },
                            onTrash = { trashing = entry },
                        )
                    }
                    if (listing.truncated) {
                        item(key = "truncated") {
                            Text(
                                stringResource(R.string.files_truncated),
                                style = Type.footnote,
                                color = colors.secondary,
                                modifier = Modifier.padding(horizontal = ScreenPadding, vertical = 8.dp),
                            )
                        }
                    }
                }
            }
        }
        model.transfer?.let { transfer ->
            Row(
                Modifier
                    .fillMaxWidth()
                    .background(colors.card)
                    .windowInsetsPadding(WindowInsets.navigationBars)
                    .padding(horizontal = ScreenPadding, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(
                        stringResource(if (transfer.upload) R.string.files_uploading else R.string.files_downloading, transfer.name),
                        style = Type.subheadline,
                        maxLines = 1,
                        overflow = TextOverflow.MiddleEllipsis,
                    )
                    LinearProgressIndicator(progress = { transfer.fraction }, modifier = Modifier.fillMaxWidth())
                }
                TextButton(onClick = model::cancelTransfer) { Text(stringResource(R.string.action_cancel)) }
            }
        }
    }

    naming?.let { current ->
        NameDialog(
            title = stringResource(
                when (current) {
                    is Naming.Create -> if (current.isDir) R.string.files_new_folder else R.string.files_new_file
                    is Naming.Rename -> R.string.files_rename
                },
            ),
            initial = (current as? Naming.Rename)?.entry?.name.orEmpty(),
            onDismiss = { naming = null },
        ) { name ->
            when (current) {
                is Naming.Create -> model.create(name, current.isDir)
                is Naming.Rename -> model.rename(current.entry, name)
            }
        }
    }
    trashing?.let { entry ->
        ConfirmDialog(
            title = stringResource(R.string.files_trash_title, entry.name),
            message = stringResource(R.string.files_trash_message),
            confirm = stringResource(R.string.files_trash),
            onConfirm = { model.trash(entry) },
            onDismiss = { trashing = null },
        )
    }
    ErrorDialog(model.errorMessage?.resolve()) { model.errorMessage = null }
}

@Composable
private fun AddMenu(enabled: Boolean, canUpload: Boolean, onCreate: (Boolean) -> Unit, onPhotos: () -> Unit, onDocuments: () -> Unit) {
    var expanded by remember { mutableStateOf(false) }
    Box {
        CircleIconButton(AppIcons.plus, stringResource(R.string.files_add), { expanded = true }, enabled = enabled)
        DropdownMenu(expanded = expanded, onDismissRequest = { expanded = false }) {
            MenuItem(stringResource(R.string.files_new_folder), AppIcons.folderPlus) { expanded = false; onCreate(true) }
            MenuItem(stringResource(R.string.files_new_file), AppIcons.document) { expanded = false; onCreate(false) }
            HorizontalDivider(thickness = 1.dp, color = themeColors.hairline)
            MenuItem(stringResource(R.string.files_upload_photos), AppIcons.image, canUpload) { expanded = false; onPhotos() }
            MenuItem(stringResource(R.string.files_upload_files), AppIcons.upload, canUpload) { expanded = false; onDocuments() }
        }
    }
}

@Composable
private fun MenuItem(text: String, icon: ImageVector, enabled: Boolean = true, destructive: Boolean = false, onClick: () -> Unit) {
    val color = if (destructive) themeColors.failure else themeColors.primary
    DropdownMenuItem(
        text = { Text(text, color = if (destructive) color else androidx.compose.ui.graphics.Color.Unspecified) },
        leadingIcon = { Icon(icon, null, Modifier.size(18.dp), tint = color) },
        enabled = enabled,
        onClick = onClick,
    )
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun EntryRow(
    entry: FileEntry,
    enabled: Boolean,
    canDownload: Boolean,
    onOpen: () -> Unit,
    onRename: () -> Unit,
    onSave: () -> Unit,
    onCopyPath: () -> Unit,
    onTrash: () -> Unit,
) {
    val colors = themeColors
    val context = LocalContext.current
    var menu by remember { mutableStateOf(false) }
    Box {
        Row(
            Modifier
                .fillMaxWidth()
                .combinedClickable(enabled = enabled, role = Role.Button, onLongClick = { menu = true }, onClick = onOpen)
                .padding(horizontal = ScreenPadding, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Icon(
                if (entry.isDir) AppIcons.folder else if (FilePreviewModel.isImage(entry.name)) AppIcons.image else AppIcons.document,
                contentDescription = null,
                tint = if (entry.isDir) colors.primary else colors.secondary,
                modifier = Modifier.size(22.dp),
            )
            Column(Modifier.weight(1f)) {
                Text(entry.name, style = Type.body, maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
                detail(context, entry)?.let { Text(it, style = Type.caption, color = colors.secondary) }
            }
            if (entry.isDir) DisclosureChevron()
        }
        DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
            MenuItem(stringResource(R.string.files_rename), AppIcons.pencil) { menu = false; onRename() }
            if (!entry.isDir) {
                MenuItem(stringResource(R.string.files_save_to_phone), AppIcons.download, canDownload) { menu = false; onSave() }
            }
            MenuItem(stringResource(R.string.files_copy_path), AppIcons.copy) { menu = false; onCopyPath() }
            MenuItem(stringResource(R.string.files_trash), AppIcons.trash, destructive = true) { menu = false; onTrash() }
        }
    }
}

@Composable
private fun NameDialog(title: String, initial: String, onDismiss: () -> Unit, onDone: (String) -> Unit) {
    var name by remember { mutableStateOf(initial) }
    AlertDialog(
        onDismissRequest = onDismiss,
        confirmButton = {
            TextButton(
                enabled = name.isNotBlank(),
                onClick = {
                    onDismiss()
                    onDone(name.trim())
                },
            ) { Text(stringResource(R.string.action_ok)) }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text(stringResource(R.string.action_cancel)) } },
        title = { Text(title) },
        text = { OutlinedTextField(name, { name = it }, label = { Text(stringResource(R.string.files_name)) }, singleLine = true) },
    )
}

/** 预览一个文件：图片、文本，别的只能存到手机。读全了的文本可以改，改完存回电脑。 */
@Composable
private fun FilePreviewScreen(model: FilePreviewModel, canSave: Boolean, onSave: () -> Unit, onBack: () -> Unit) {
    val colors = themeColors
    val scope = rememberCoroutineScope()
    var editing by remember { mutableStateOf(false) }
    var draft by remember { mutableStateOf("") }
    var decoded by remember { mutableStateOf(false) }
    LaunchedEffect(model) { model.load() }
    if (editing) BackHandler { editing = false }

    Column(Modifier.fillMaxSize().background(colors.page)) {
        TopBar(
            onBack = if (editing) ({ editing = false }) else onBack,
            actions = {
                val content = model.content
                if (editing) {
                    TextButton(enabled = !model.isSaving, onClick = { scope.launch { if (model.save(draft)) editing = false } }) {
                        Text(stringResource(R.string.files_save))
                    }
                } else if (model.isEditable && content is FilePreviewModel.Content.Text) {
                    CircleIconButton(AppIcons.pencil, stringResource(R.string.files_edit), {
                        draft = content.text
                        editing = true
                    })
                }
            },
        ) {
            LeadingTitle(model.entry.name)
        }
        Box(Modifier.weight(1f).fillMaxWidth()) {
            when (val content = model.content) {
                FilePreviewModel.Content.Loading ->
                    LoadingState(stringResource(R.string.files_loading), Modifier.align(Alignment.Center))
                is FilePreviewModel.Content.Image -> {
                    val bitmap by produceState<Bitmap?>(null, content) {
                        value = withContext(Dispatchers.Default) { decodeForScreen(content.data) }
                        decoded = true
                    }
                    val shown = bitmap
                    when {
                        shown != null -> Image(
                            shown.asImageBitmap(),
                            model.entry.name,
                            Modifier.fillMaxSize().padding(ScreenPadding),
                            contentScale = ContentScale.Inside,
                        )
                        decoded -> Unpreviewable(canSave, onSave, Modifier.align(Alignment.Center))
                        else -> LoadingState(stringResource(R.string.files_loading), Modifier.align(Alignment.Center))
                    }
                }
                is FilePreviewModel.Content.Text -> if (editing) {
                    OutlinedTextField(
                        draft,
                        { draft = it },
                        textStyle = Type.footnote.copy(fontFamily = FontFamily.Monospace),
                        modifier = Modifier.fillMaxSize().padding(ScreenPadding),
                    )
                } else {
                    Column(
                        Modifier.fillMaxSize().verticalScroll(rememberScrollState()).horizontalScroll(rememberScrollState())
                            .padding(ScreenPadding),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        SelectionContainer {
                            Text(content.text, style = Type.footnote.copy(fontFamily = FontFamily.Monospace), softWrap = false)
                        }
                        if (!content.whole) {
                            Text(stringResource(R.string.files_preview_cut), style = Type.footnote, color = colors.secondary)
                        }
                    }
                }
                FilePreviewModel.Content.Binary -> Unpreviewable(canSave, onSave, Modifier.align(Alignment.Center))
                is FilePreviewModel.Content.Failed ->
                    EmptyState(stringResource(R.string.files_unreadable), content.message.resolve(), Modifier.align(Alignment.Center))
            }
        }
    }
    if (model.conflict) {
        ConfirmDialog(
            title = stringResource(R.string.files_conflict_title),
            message = stringResource(R.string.files_conflict_message),
            confirm = stringResource(R.string.files_overwrite),
            onConfirm = { scope.launch { if (model.save(draft, overwrite = true)) editing = false } },
            onDismiss = { model.conflict = false },
        )
    }
    ErrorDialog(model.errorMessage?.resolve()) { model.errorMessage = null }
}

@Composable
private fun Unpreviewable(canSave: Boolean, onSave: () -> Unit, modifier: Modifier) {
    EmptyState(stringResource(R.string.files_unpreviewable), stringResource(R.string.files_unpreviewable_detail), modifier) {
        TextButton(enabled = canSave, onClick = onSave) { Text(stringResource(R.string.files_save_to_phone)) }
    }
}

/** 解出预览用的图：长边缩到不超过 [MAX_PREVIEW_SIDE]，原尺寸的大图画出来会超过系统给一张位图的上限；解不出来时为空。 */
private fun decodeForScreen(data: ByteArray): Bitmap? {
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeByteArray(data, 0, data.size, bounds)
    if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
    var sample = 1
    while (maxOf(bounds.outWidth, bounds.outHeight) / sample > MAX_PREVIEW_SIDE) sample *= 2
    return BitmapFactory.decodeByteArray(data, 0, data.size, BitmapFactory.Options().apply { inSampleSize = sample })
}

private const val MAX_PREVIEW_SIDE = 4096

/** 路径的最后一段；电脑是 Windows 时分隔符是 `\`。 */
private fun lastSegment(path: String): String = path.split('/', '\\').lastOrNull { it.isNotEmpty() } ?: path

/** 大小和修改时间。 */
private fun detail(context: Context, entry: FileEntry): String? {
    val date = entry.modifiedMs.takeIf { it > 0 }?.let {
        DateUtils.formatDateTime(context, it, DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_SHOW_TIME or DateUtils.FORMAT_ABBREV_ALL)
    }
    if (entry.isDir) return date
    return listOfNotNull(Formatter.formatShortFileSize(context, entry.size), date).joinToString(" · ")
}

/** 把挑的内容拷进缓存目录下新建的子目录，保留原来的文件名；读不出来时为空。 */
private fun copyToCache(context: Context, uri: Uri): UploadItem? = runCatching {
    val resolver = context.contentResolver
    val name = resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
        if (cursor.moveToFirst()) cursor.getString(0) else null
    } ?: uri.lastPathSegment ?: "upload"
    val folder = File(context.cacheDir, "uploads/${UUID.randomUUID()}").apply { mkdirs() }
    val file = File(folder, File(name).name)
    resolver.openInputStream(uri)?.use { input -> file.outputStream().use { input.copyTo(it) } } ?: return null
    UploadItem(file, name)
}.getOrNull()
