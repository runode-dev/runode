package dev.runode.mobile.protocol

import kotlin.test.assertEquals
import kotlin.test.assertTrue
import org.junit.Test

/** 宿主 `runode_protocol::remote_files` 的样例，两边的测试读同一批文件。 */
class RemoteFilesTests {
    private val version = FileVersion(size = 1234, modifiedMs = 1_765_432_100_000)

    @Test
    fun clientMessagesMatchTheSamples() {
        val cases = listOf(
            "files_hello.json" to FilesClientMsg.FilesHello(version = filesVersion),
            "list.json" to FilesClientMsg.List(path = "/Users/ethan/项目"),
            "list_home.json" to FilesClientMsg.List(path = null),
            "read.json" to FilesClientMsg.Read(path = "/Users/ethan/项目/README.md", max = 1_048_576),
            "write_new.json" to FilesClientMsg.Write("/Users/ethan/项目", "照片.jpg", 245_760, WriteMode.New),
            "write_replace.json" to FilesClientMsg.Write("/Users/ethan", "a.txt", 3, WriteMode.Replace),
            "write_edit.json" to FilesClientMsg.Write("/Users/ethan/项目", "README.md", 1240, WriteMode.Edit(version)),
            "create.json" to FilesClientMsg.Create("/Users/ethan/项目", "docs", isDir = true),
            "rename.json" to FilesClientMsg.Rename("/Users/ethan/项目/a.txt", "b.txt"),
            "trash.json" to FilesClientMsg.Trash("/Users/ethan/项目/b.txt"),
        )
        for ((name, message) in cases) {
            val json = encodeToJson(FilesClientMsg.serializer(), message)
            assertTrue(sameJson(json, Samples.json("remote_files", name)), name)
        }
    }

    @Test
    fun hostMessagesMatchTheSamples() {
        val cases = listOf(
            "ready.json" to FilesHostMsg.Ready,
            "incompatible.json" to FilesHostMsg.Incompatible(version = 1u),
            "listing.json" to FilesHostMsg.Listing(
                path = "/Users/ethan/项目",
                parent = "/Users/ethan",
                entries = listOf(
                    FileEntry("src", "/Users/ethan/项目/src", isDir = true, size = 0, modifiedMs = 1_765_432_000_000),
                    FileEntry(
                        "README.md", "/Users/ethan/项目/README.md", isDir = false, size = 1234,
                        modifiedMs = 1_765_432_100_000,
                    ),
                ),
                truncated = false,
            ),
            "listing_root.json" to FilesHostMsg.Listing(path = "/", parent = null, entries = emptyList(), truncated = true),
            "content.json" to FilesHostMsg.Content(len = 1234, size = 1234, version = version),
            "written.json" to FilesHostMsg.Written(version),
            "done.json" to FilesHostMsg.Done,
            "failed_changed.json" to FilesHostMsg.Failed(FailureKind.Changed, "the file changed since it was read"),
        )
        for ((name, message) in cases) {
            assertEquals(message, decode(FilesHostMsg.serializer(), Samples.json("remote_files", name)), name)
        }
    }

    @Test
    fun aFutureFailureKindReadsAsUnknown() {
        val text = """{"type":"failed","kind":"quota_exceeded","message":"something new"}"""
        assertEquals(FilesHostMsg.Failed(FailureKind.Unknown, "something new"), decode(FilesHostMsg.serializer(), text))
    }

    @Test
    fun theLimitsMatchTheHost() {
        assertEquals(1024 * 1024, maxFilesFrame)
        assertEquals(4L * 1024 * 1024 * 1024, maxWriteBytes)
        assertEquals(8L * 1024 * 1024, maxEditBytes)
    }
}
