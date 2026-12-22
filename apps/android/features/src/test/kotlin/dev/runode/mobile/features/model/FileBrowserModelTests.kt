package dev.runode.mobile.features.model

import dev.runode.mobile.connection.FileContent
import dev.runode.mobile.connection.FileListing
import dev.runode.mobile.connection.FileService
import dev.runode.mobile.connection.FilesFailure
import dev.runode.mobile.connection.FilesProgress
import dev.runode.mobile.features.R
import dev.runode.mobile.protocol.FailureKind
import dev.runode.mobile.protocol.FileEntry
import dev.runode.mobile.protocol.FileVersion
import dev.runode.mobile.protocol.WriteMode
import java.io.File
import java.io.IOException
import java.io.OutputStream
import java.nio.file.Files
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import org.junit.Rule

/**
 * 文件页：从给的目录开始列，连接坏了下一件事重新连，上传跳过同名的、传完删掉手机上的临时文件；预览按内容认文本，存的时候文件
 * 被改过就问，覆盖时带着新读到的版本。
 */
@OptIn(ExperimentalCoroutinesApi::class)
class FileBrowserModelTests {
    @get:Rule val main = MainDispatcherRule()

    /** 假的电脑：一个目录 `/w` 里有 [files]，记下收到的请求。 */
    private class FakeFiles {
        val files = mutableMapOf("a.txt" to "hello".encodeToByteArray())
        var version = FileVersion(5, 1)
        val requests = mutableListOf<String>()
        var opened = 0
        var closed = 0

        /** 不为空时下一个请求报这个错，报过就清掉。 */
        var failNext: Exception? = null

        fun open(): FileService {
            opened += 1
            return object : FileService {
                override suspend fun list(path: String?): FileListing {
                    record("list ${path ?: "~"}")
                    val entries = files.map { (name, data) -> FileEntry(name, "/w/$name", false, data.size.toLong(), 0) }
                    return FileListing(path ?: "/w", "/", entries.sortedBy { it.name }, truncated = false)
                }

                override suspend fun read(path: String, max: Long): FileContent {
                    record("read $path $max")
                    val data = files.getValue(path.removePrefix("/w/"))
                    return FileContent(data.copyOf(minOf(max, data.size.toLong()).toInt()), data.size.toLong(), version)
                }

                override suspend fun download(path: String, output: OutputStream, progress: FilesProgress?) = error("unused")

                override suspend fun write(data: ByteArray, dir: String, name: String, mode: WriteMode): FileVersion {
                    record("write $dir/$name $mode")
                    if (mode is WriteMode.Edit && mode.version != version) throw FilesFailure(FailureKind.Changed, "changed")
                    files[name] = data
                    version = FileVersion(data.size.toLong(), version.modifiedMs + 1)
                    return version
                }

                override suspend fun upload(file: File, dir: String, name: String, mode: WriteMode, progress: FilesProgress?): FileVersion {
                    record("upload $dir/$name")
                    files[name] = file.readBytes()
                    progress?.invoke(file.length(), file.length())
                    return FileVersion(file.length(), 1)
                }

                override suspend fun create(dir: String, name: String, isDir: Boolean) {
                    record("create $dir/$name")
                    if (name in files) throw FilesFailure(FailureKind.Exists, "exists")
                    files[name] = ByteArray(0)
                }

                override suspend fun rename(path: String, name: String) = record("rename $path $name")

                override suspend fun trash(path: String) = record("trash $path")

                override fun close() {
                    closed += 1
                }
            }
        }

        private fun record(request: String) {
            requests += request
            failNext?.let {
                failNext = null
                throw it
            }
        }
    }

    private val fake = FakeFiles()
    private val machine = machineRecord()

    private fun browser(start: String? = "/w") = FileBrowserModel(machine, start, { fake.open() })

    @Test fun listsTheStartDirectoryAndReconnectsAfterABrokenLink() = runTest {
        val model = browser()
        model.load()
        advanceUntilIdle()
        assertEquals(listOf("a.txt"), model.listing?.entries?.map { it.name })
        assertEquals(listOf("list /w"), fake.requests)

        fake.failNext = IOException("reset")
        model.load()
        advanceUntilIdle()
        assertEquals(UiText.Raw("reset"), model.errorMessage)
        assertEquals(1, fake.closed)

        model.load()
        advanceUntilIdle()
        assertEquals(2, fake.opened)
        model.close()
    }

    @Test fun aRefusedRequestKeepsTheConnectionAndRelists() = runTest {
        val model = browser()
        model.load()
        advanceUntilIdle()
        model.create("a.txt", isDir = false)
        advanceUntilIdle()
        assertEquals(UiText.res(R.string.files_failure_exists), model.errorMessage)
        assertEquals(listOf("list /w", "create /w/a.txt", "list /w"), fake.requests)
        assertEquals(1, fake.opened)
        assertEquals(0, fake.closed)
        model.close()
    }

    @Test fun uploadSkipsExistingNamesAndDeletesThePhoneCopies() = runTest {
        val model = browser()
        model.load()
        advanceUntilIdle()
        val folder = Files.createTempDirectory("upload").toFile()
        val items = listOf("a.txt", "b.txt").map { name -> UploadItem(File(folder, name).apply { writeText(name) }, name) }

        model.upload(items, "/w")
        advanceUntilIdle()

        assertEquals("b.txt", fake.files["b.txt"]?.decodeToString())
        assertEquals("hello", fake.files["a.txt"]?.decodeToString())
        assertEquals(UiText.res(R.string.files_upload_skipped, "a.txt"), model.errorMessage)
        assertTrue(items.none { it.file.exists() })
        assertNull(model.transfer)
        assertEquals(listOf("a.txt", "b.txt"), model.listing?.entries?.map { it.name })
        folder.delete()
        model.close()
    }

    @Test fun savingAChangedFileAsksAndOverwritesWithTheFreshVersion() = runTest {
        val model = browser()
        model.load()
        advanceUntilIdle()
        val preview = FilePreviewModel(model.listing!!.entries.single(), model)
        preview.load()
        assertEquals(FilePreviewModel.Content.Text("hello", whole = true), preview.content)
        assertTrue(preview.isEditable)

        fake.version = FileVersion(5, 9)
        assertFalse(preview.save("bye"))
        assertTrue(preview.conflict)
        assertEquals("hello", fake.files["a.txt"]?.decodeToString())

        assertTrue(preview.save("bye", overwrite = true))
        assertEquals("bye", fake.files["a.txt"]?.decodeToString())
        assertEquals("write /w/a.txt Edit(version=FileVersion(size=5, modifiedMs=9))", fake.requests.last())
        model.close()
    }

    @Test fun aPreviewSavesIntoItsOwnDirectoryAfterTheListMovedOn() = runTest {
        val model = browser()
        model.load()
        advanceUntilIdle()
        val preview = FilePreviewModel(model.listing!!.entries.single(), model)
        preview.load()
        model.go("/other")
        assertTrue(preview.save("bye"))
        assertEquals("write /w/a.txt Edit(version=FileVersion(size=5, modifiedMs=1))", fake.requests.last())
        model.close()
    }

    @Test fun classifiesByContent() {
        val version = FileVersion(0, 0)
        fun content(data: ByteArray, size: Long = data.size.toLong()) = FileContent(data, size, version)
        val text = "日志".encodeToByteArray()

        assertEquals(FilePreviewModel.Content.Text("日志", whole = true), FilePreviewModel.classify(content(text), "log"))
        // 只读了开头，末尾截断在一个字中间。
        val cut = FilePreviewModel.classify(content(text.copyOf(4), 100), "log")
        assertEquals(FilePreviewModel.Content.Text("日", whole = false), cut)
        assertEquals(FilePreviewModel.Content.Binary, FilePreviewModel.classify(content(byteArrayOf(1, 0, 2)), "a.bin"))
        assertIs<FilePreviewModel.Content.Image>(FilePreviewModel.classify(content(byteArrayOf(1, 2)), "a.PNG"))
        assertEquals(FilePreviewModel.Content.Binary, FilePreviewModel.classify(content(byteArrayOf(1, 2), 10), "a.png"))
    }
}
