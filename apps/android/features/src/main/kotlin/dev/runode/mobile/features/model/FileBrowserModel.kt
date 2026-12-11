package dev.runode.mobile.features.model

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.runode.mobile.connection.FileContent
import dev.runode.mobile.connection.FileListing
import dev.runode.mobile.connection.FilesFailure
import dev.runode.mobile.connection.FilesProgress
import dev.runode.mobile.connection.LinkFailure
import dev.runode.mobile.connection.MachineRecord
import dev.runode.mobile.features.R
import dev.runode.mobile.protocol.FailureKind
import dev.runode.mobile.protocol.FileEntry
import dev.runode.mobile.protocol.FileVersion
import dev.runode.mobile.protocol.WriteMode
import java.io.File
import java.io.OutputStream
import java.nio.ByteBuffer
import java.nio.charset.CharacterCodingException
import java.nio.charset.CodingErrorAction
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/** 一条管理电脑上的文件的连接，真的是 `FilesConnection`，测试换成假的。 */
interface FileService {
    suspend fun list(path: String?): FileListing

    suspend fun read(path: String, max: Long): FileContent

    /** 把整个文件写进 [output]，[output] 由调用方关。 */
    suspend fun download(path: String, output: OutputStream, progress: FilesProgress?)

    suspend fun write(data: ByteArray, dir: String, name: String, mode: WriteMode): FileVersion

    suspend fun upload(file: File, dir: String, name: String, mode: WriteMode, progress: FilesProgress?): FileVersion

    suspend fun create(dir: String, name: String, isDir: Boolean)

    suspend fun rename(path: String, name: String)

    suspend fun trash(path: String)

    fun close()
}

/** 连上一台电脑的文件服务。App 入口给真的（`FilesConnection.open`），演示模式和测试不给。 */
typealias FilesOpener = suspend (MachineRecord) -> FileService

/** 要上传的一个文件：手机上的临时文件和在电脑上要起的名字。 */
data class UploadItem(val file: File, val name: String)

/**
 * 一台电脑上的文件页：一级级浏览目录，新建、改名、移到废纸篓，上传、下载，打开文件预览和编辑（[FilePreviewModel]）。浏览和
 * 改文件经一条连接一件件地办；上传、下载各开一条，传的时候还能接着浏览，取消就断开那条。连接断了下一件事重新连。在主线程上用。
 */
class FileBrowserModel(val machine: MachineRecord, private val start: String?, private val open: FilesOpener) {
    /** 正在传的一个文件；[fraction] 是传了的比例，0 到 1。 */
    data class Transfer(val upload: Boolean, val name: String, val fraction: Float)

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)

    /** 现在列着的目录；还没列出来时为空。 */
    var listing by mutableStateOf<FileListing?>(null)
        private set

    /** 在等列目录的回话。 */
    var isLoading by mutableStateOf(false)
        private set

    /** 在办新建、改名、移到废纸篓。 */
    var isBusy by mutableStateOf(false)
        private set
    var transfer by mutableStateOf<Transfer?>(null)
        private set

    /** 出的错，页面弹出来说。 */
    var errorMessage by mutableStateOf<UiText?>(null)

    private var connection: FileService? = null

    /** 浏览的连接上一次只办一件。 */
    private val lock = Mutex()
    private var transferJob: Job? = null
    private var transferConnection: FileService? = null

    fun load() {
        scope.launch { go(listing?.path ?: start) }
    }

    fun open(path: String?) {
        scope.launch { go(path) }
    }

    /** 列目录 [path]，为空时列家目录。 */
    suspend fun go(path: String?) {
        isLoading = true
        try {
            listing = serial { it.list(path) }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            errorMessage = message(e)
        } finally {
            isLoading = false
        }
    }

    fun create(name: String, isDir: Boolean) {
        val dir = listing?.path ?: return
        change { it.create(dir, name, isDir) }
    }

    fun rename(entry: FileEntry, name: String) {
        if (name == entry.name) return
        change { it.rename(entry.path, name) }
    }

    fun trash(entry: FileEntry) {
        change { it.trash(entry.path) }
    }

    /** 读文件的开头给预览用，走浏览的那条连接。 */
    internal suspend fun read(entry: FileEntry, max: Long): FileContent = serial { it.read(entry.path, max) }

    /** 把改过的文本存成目录 [dir] 里的 [name]，走浏览的那条连接。 */
    internal suspend fun write(data: ByteArray, dir: String, name: String, mode: WriteMode): FileVersion =
        serial { it.write(data, dir, name, mode) }

    /**
     * 把 [items] 一个个传进电脑上的目录 [dir]（用户挑文件时列着的那个），已知同名的已经有了就跳过并说出来；正在传别的时不传，
     * 说出来。传完（不论成败、传没传）删掉手机上的这些临时文件。
     */
    fun upload(items: List<UploadItem>, dir: String) {
        if (transferJob != null) {
            items.forEach { it.file.delete() }
            errorMessage = UiText.res(R.string.files_upload_busy)
            return
        }
        val existing = if (listing?.path == dir) listing?.entries?.map { it.name }?.toSet().orEmpty() else emptySet()
        transferJob = scope.launch {
            val skipped = mutableListOf<String>()
            try {
                for (item in items) {
                    if (item.name in existing) {
                        skipped += item.name
                        continue
                    }
                    transfer = Transfer(upload = true, item.name, 0f)
                    transferService().upload(item.file, dir, item.name, WriteMode.New) { done, total -> progress(done, total) }
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                errorMessage = message(e)
            } finally {
                withContext(NonCancellable) { items.forEach { it.file.delete() } }
                finishTransfer()
            }
            if (skipped.isNotEmpty() && errorMessage == null) {
                errorMessage = UiText.res(R.string.files_upload_skipped, skipped.joinToString("、"))
            }
            // 传的时候用户可能进了别的目录，那就不把列表拉回来。
            if (listing?.path == dir) go(dir)
        }
    }

    /**
     * 把整个文件下载进 [output]（用户在系统的「存储到」里挑的地方），完了关掉它；没下完（出错、取消）时再调 [discard] 删掉
     * 那个只写了一半的文件。
     */
    fun download(entry: FileEntry, output: OutputStream, discard: () -> Unit) {
        if (transferJob != null) {
            output.close()
            discard()
            return
        }
        transferJob = scope.launch {
            transfer = Transfer(upload = false, entry.name, 0f)
            var finished = false
            try {
                transferService().download(entry.path, output) { done, total -> progress(done, total) }
                finished = true
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                errorMessage = message(e)
            } finally {
                withContext(NonCancellable + Dispatchers.IO) {
                    runCatching { output.close() }
                    if (!finished) runCatching { discard() }
                }
                finishTransfer()
            }
        }
    }

    /** 不传了：断开传文件的那条连接，电脑删掉没收完的文件。 */
    fun cancelTransfer() {
        transferJob?.cancel()
        transferConnection?.close()
    }

    /** 离开这一页：断开连接，没传完的不传了。 */
    fun close() {
        cancelTransfer()
        connection?.close()
        connection = null
        scope.cancel()
    }

    private fun progress(done: Long, total: Long) {
        if (transfer == null) return
        transfer = transfer?.copy(fraction = if (total == 0L) 1f else done.toFloat() / total)
    }

    private fun finishTransfer() {
        transfer = null
        transferJob = null
        transferConnection?.close()
        transferConnection = null
    }

    private suspend fun transferService(): FileService = open(machine).also { transferConnection = it }

    /** 办一件改文件的事，办完重新列目录；办不成也重新列，看到的才是电脑上现在的样子。 */
    private fun change(body: suspend (FileService) -> Unit) {
        scope.launch {
            isBusy = true
            try {
                serial(body)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                errorMessage = message(e)
            } finally {
                isBusy = false
            }
            go(listing?.path)
        }
    }

    /** 等前面的事办完，在浏览的连接上办 [body]。连接出了 [FilesFailure] 以外的错就丢掉，下一件重新连。 */
    private suspend fun <T> serial(body: suspend (FileService) -> T): T = lock.withLock {
        val service = connection ?: open(machine).also { connection = it }
        try {
            body(service)
        } catch (e: FilesFailure) {
            throw e
        } catch (e: Exception) {
            service.close()
            if (connection === service) connection = null
            throw e
        }
    }

    companion object {
        internal fun message(error: Exception): UiText = when (error) {
            is FilesFailure -> when (error.kind) {
                FailureKind.NotFound -> UiText.res(R.string.files_failure_not_found)
                FailureKind.Exists -> UiText.res(R.string.files_failure_exists)
                FailureKind.Changed -> UiText.res(R.string.files_failure_changed)
                FailureKind.TooLarge -> UiText.res(R.string.files_failure_too_large)
                FailureKind.BadName -> UiText.res(R.string.files_failure_bad_name)
                FailureKind.Other, FailureKind.Unknown -> UiText.res(R.string.files_failure_other, error.message)
            }
            is LinkFailure -> Presentation.linkFailure(error)
            else -> UiText.Raw(error.message ?: error.toString())
        }
    }
}

/**
 * 预览、编辑一个文件：读开头（图片最多 [imageLimit]，别的最多 [limit] 字节），认成图片、文本或别的；整个读下来的文本可以改了存
 * 回去，存的时候带着读到的版本，文件在电脑上被改过就不覆盖，问用户。
 */
class FilePreviewModel(val entry: FileEntry, private val browser: FileBrowserModel) {
    /** [entry] 所在的目录，存回去时用；浏览页之后换了目录也不跟着变。[entry] 要是浏览页现在列着的目录里的一项。 */
    private val dir: String? = browser.listing?.path

    sealed class Content {
        data object Loading : Content()

        class Image(val data: ByteArray) : Content()

        /** [whole] 为假时只读了开头，不能改。 */
        data class Text(val text: String, val whole: Boolean) : Content()

        /** 不是能预览的文件，只能下载。 */
        data object Binary : Content()

        data class Failed(val message: UiText) : Content()
    }

    var content by mutableStateOf<Content>(Content.Loading)
        private set
    var isSaving by mutableStateOf(false)
        private set

    /** 存的时候发现文件在电脑上被改过了，等用户选覆盖还是放弃。 */
    var conflict by mutableStateOf(false)
    var errorMessage by mutableStateOf<UiText?>(null)

    private var version: FileVersion? = null

    val isEditable: Boolean get() = (content as? Content.Text)?.whole == true

    suspend fun load() {
        content = Content.Loading
        content = try {
            val read = browser.read(entry, if (isImage(entry.name)) imageLimit else limit)
            version = read.version
            classify(read, entry.name)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            Content.Failed(FileBrowserModel.message(e))
        }
    }

    /** 存回 [text]；[overwrite] 时不管电脑上的文件改没改过，照样保留文件的权限。存好返回真。 */
    suspend fun save(text: String, overwrite: Boolean = false): Boolean {
        var version = version ?: return false
        val dir = dir ?: return false
        isSaving = true
        try {
            if (overwrite) version = browser.read(entry, 0).version
            this.version = browser.write(text.encodeToByteArray(), dir, entry.name, WriteMode.Edit(version))
            content = Content.Text(text, whole = true)
            return true
        } catch (e: CancellationException) {
            throw e
        } catch (e: FilesFailure) {
            if (e.kind == FailureKind.Changed) conflict = true else errorMessage = FileBrowserModel.message(e)
        } catch (e: Exception) {
            errorMessage = FileBrowserModel.message(e)
        } finally {
            isSaving = false
        }
        return false
    }

    companion object {
        /** 预览文本最多读这么多字节。 */
        const val limit: Long = 1L shl 20

        /** 预览图片最多读这么多字节，再大的只能下载。 */
        const val imageLimit: Long = 32L shl 20

        private val imageExtensions = setOf("png", "jpg", "jpeg", "gif", "webp", "heic", "heif", "bmp")

        fun isImage(name: String): Boolean = name.substringAfterLast('.', "").lowercase() in imageExtensions

        /**
         * 按扩展名认图片（读全了才算），别的按内容：能按 UTF-8 读出来又没有 NUL 的是文本（只读了开头时末尾截断的字不算错）。
         */
        internal fun classify(read: FileContent, name: String): Content {
            if (isImage(name)) return if (read.isWhole) Content.Image(read.data) else Content.Binary
            if (read.data.any { it == 0.toByte() }) return Content.Binary
            val cuts = if (read.isWhole) 0..0 else 0..minOf(3, read.data.size)
            for (cut in cuts) {
                decode(read.data, read.data.size - cut)?.let { return Content.Text(it, read.isWhole) }
            }
            return Content.Binary
        }

        private fun decode(data: ByteArray, length: Int): String? = try {
            Charsets.UTF_8.newDecoder()
                .onMalformedInput(CodingErrorAction.REPORT)
                .onUnmappableCharacter(CodingErrorAction.REPORT)
                .decode(ByteBuffer.wrap(data, 0, length))
                .toString()
        } catch (_: CharacterCodingException) {
            null
        }
    }
}
