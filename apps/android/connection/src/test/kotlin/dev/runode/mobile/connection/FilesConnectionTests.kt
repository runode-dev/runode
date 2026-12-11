package dev.runode.mobile.connection

import dev.runode.mobile.protocol.FailureKind
import dev.runode.mobile.protocol.FileVersion
import dev.runode.mobile.protocol.Frame
import dev.runode.mobile.protocol.FrameKind
import dev.runode.mobile.protocol.GateMessage
import dev.runode.mobile.protocol.WriteMode
import dev.runode.mobile.protocol.filesVersion
import dev.runode.mobile.protocol.maxEditBytes
import dev.runode.mobile.protocol.maxFilesFrame
import java.io.ByteArrayOutputStream
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertTrue
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.async
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Test

/** 管理文件的连接：门禁后先发 `files_hello`，等电脑的 `ready`；之后一问一答，文件的内容走 `Media` 帧。 */
class FilesConnectionTests {
    private val machine = sampleMachine()
    private val keys = MemoryDeviceKeyStore().also { it.generate(machine.id) }
    private val supply = TransportSupply()

    /** 扮演电脑走完门禁，收下 `files_hello` 后回 [reply]。 */
    private suspend fun admit(host: FakeHost, reply: String = """{"type":"ready"}""") {
        host.challenge()
        assertNotNull(host.readControl())
        host.send(GateMessage.Accepted(machine.deviceId))
        val hello = assertNotNull(host.readControl())
        assertEquals("files_hello", hello["type"]?.jsonPrimitive?.content)
        assertEquals(filesVersion.toInt(), hello["version"]?.jsonPrimitive?.int)
        host.send(reply)
    }

    private suspend fun connect(scope: CoroutineScope): Pair<FilesConnection, FakeHost> {
        val transport = FakeTransport()
        supply.add(transport)
        val host = FakeHost(transport)
        val opened = scope.async { FilesConnection.open(machine, keys, NoDiscovery, open = supply.opener) }
        admit(host)
        return opened.await() to host
    }

    @Test
    fun theChunksFitInAFrame() {
        assertTrue(FilesConnection.chunkBytes <= maxFilesFrame)
    }

    @Test
    fun listsADirectory() = test { scope ->
        val (connection, host) = connect(scope)
        val listing = scope.async { connection.list(null) }
        assertEquals("list", host.readControl()?.get("type")?.jsonPrimitive?.content)
        host.send(
            """{"type":"listing","path":"/u/项目","parent":"/u","entries":[{"name":"src","path":"/u/项目/src","is_dir":true,"size":0,"modified_ms":1}]}""",
        )
        val read = listing.await()
        assertEquals("/u/项目" to "/u", read.path to read.parent)
        assertEquals(listOf("src"), read.entries.map { it.name })
        assertFalse(read.truncated)
    }

    /** 读文件：`content` 之后的内容帧接起来；同一条连接接着办下一件。 */
    @Test
    fun readsContentFrames() = test { scope ->
        val (connection, host) = connect(scope)
        val content = ByteArray(1000) { (it * 7).toByte() }
        val reading = scope.async { connection.read("/a.txt", 4096) }
        assertEquals(4096, host.readControl()?.get("max")?.jsonPrimitive?.int)
        host.send("""{"type":"content","len":1000,"size":5000,"version":{"size":5000,"modified_ms":7}}""")
        host.send(Frame(FrameKind.Media, 0u, content.copyOfRange(0, 400)))
        host.send(Frame(FrameKind.Media, 0u, content.copyOfRange(400, 1000)))
        val read = reading.await()
        assertContentEquals(content, read.data)
        assertEquals(5000L, read.size)
        assertFalse(read.isWhole)
        assertEquals(FileVersion(5000, 7), read.version)

        val renaming = scope.async { connection.rename("/a.txt", "b.txt") }
        assertEquals("b.txt", host.readControl()?.get("name")?.jsonPrimitive?.content)
        host.send("""{"type":"done"}""")
        renaming.await()
    }

    /** 下载一块块写进给的输出流，按块报进度。 */
    @Test
    fun downloadsIntoAStream() = test { scope ->
        val (connection, host) = connect(scope)
        val content = ByteArray(3000) { (it * 3).toByte() }
        val output = ByteArrayOutputStream()
        val reports = mutableListOf<Long>()
        val downloading = scope.async { connection.download("/big.bin", output) { done, _ -> reports += done } }
        assertNotNull(host.readControl())
        host.send("""{"type":"content","len":3000,"size":3000,"version":{"size":3000,"modified_ms":1}}""")
        for (start in 0 until 3000 step 1000) {
            host.send(Frame(FrameKind.Media, 0u, content.copyOfRange(start, start + 1000)))
        }
        downloading.await()
        assertContentEquals(content, output.toByteArray())
        assertEquals(listOf(1000L, 2000L, 3000L), reports)
    }

    /** 超过上限的编辑不发出去就回绝，连接照旧能用。 */
    @Test
    fun anOversizedEditIsRefusedWithoutSending() = test { scope ->
        val (connection, host) = connect(scope)
        val failure = assertFailsWith<FilesFailure> {
            connection.write(ByteArray(maxEditBytes.toInt() + 1), "/d", "n", WriteMode.Edit(FileVersion(3, 9)))
        }
        assertEquals(FailureKind.TooLarge, failure.kind)
        val listing = scope.async { connection.list(null) }
        assertEquals("list", host.readControl()?.get("type")?.jsonPrimitive?.content)
        host.send("""{"type":"listing","path":"/","entries":[]}""")
        assertEquals("/", listing.await().path)
    }

    /** 写文件：先报长度和方式，再分块发内容，等 `written`。 */
    @Test
    fun writesInChunks() = test { scope ->
        val (connection, host) = connect(scope)
        val content = ByteArray(FilesConnection.chunkBytes + 10) { it.toByte() }
        val writing = scope.async { connection.write(content, "/d", "n", WriteMode.Edit(FileVersion(3, 9))) }
        val header = assertNotNull(host.readControl())
        assertEquals("write", header["type"]?.jsonPrimitive?.content)
        assertEquals(content.size, header["len"]?.jsonPrimitive?.int)
        assertEquals("edit", header["mode"]?.jsonObject?.get("kind")?.jsonPrimitive?.content)
        var received = ByteArray(0)
        while (received.size < content.size) {
            val frame = assertNotNull(host.readFrame())
            assertEquals(FrameKind.Media, frame.kind)
            received += frame.payload
        }
        assertContentEquals(content, received)
        host.send("""{"type":"written","version":{"size":265,"modified_ms":10}}""")
        assertEquals(FileVersion(265, 10), writing.await())
    }

    /** 电脑办不了时抛 [FilesFailure]，连接照旧能用。 */
    @Test
    fun aFailureKeepsTheConnection() = test { scope ->
        val (connection, host) = connect(scope)
        val creating = scope.async { runCatching { connection.create("/d", "x", isDir = true) } }
        assertNotNull(host.readControl())
        host.send("""{"type":"failed","kind":"exists","message":"File exists"}""")
        assertEquals(FilesFailure(FailureKind.Exists, "File exists"), creating.await().exceptionOrNull())

        val trashing = scope.async { connection.trash("/d/x") }
        assertNotNull(host.readControl())
        host.send("""{"type":"done"}""")
        trashing.await()
    }

    @Test
    fun aDifferentVersionIsIncompatible() = test { scope ->
        val transport = FakeTransport()
        supply.add(transport)
        val host = FakeHost(transport)
        val opened = scope.async { runCatching { FilesConnection.open(machine, keys, NoDiscovery, open = supply.opener) } }
        admit(host, reply = """{"type":"incompatible","version":9}""")
        assertIs<LinkFailure.Incompatible>(opened.await().exceptionOrNull())
    }
}
