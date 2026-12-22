package dev.runode.mobile.connection

import dev.runode.mobile.protocol.FailureKind
import dev.runode.mobile.protocol.FileEntry
import dev.runode.mobile.protocol.FileVersion
import dev.runode.mobile.protocol.FilesClientMsg
import dev.runode.mobile.protocol.FilesHostMsg
import dev.runode.mobile.protocol.Frame
import dev.runode.mobile.protocol.FrameKind
import dev.runode.mobile.protocol.WriteMode
import dev.runode.mobile.protocol.filesVersion
import dev.runode.mobile.protocol.maxEditBytes
import dev.runode.mobile.protocol.maxWriteBytes
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileInputStream
import java.io.InputStream
import java.io.OutputStream
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/** 传文件的进度：已经传了 [done] 字节，一共 [total] 字节。在调用的协程里报。 */
typealias FilesProgress = (done: Long, total: Long) -> Unit

/** 列出来的一个目录：实际列的目录、上一级（已经是根时为空）、目录里的项（目录在前，按名字排好）、是不是没列全。 */
data class FileListing(val path: String, val parent: String?, val entries: List<FileEntry>, val truncated: Boolean)

/** 读到的文件开头；[size] 是整个文件的字节数，比 [data] 长时后面没读。 */
class FileContent(val data: ByteArray, val size: Long, val version: FileVersion) {
    val isWhole: Boolean get() = data.size.toLong() == size
}

/** 电脑办不了一个请求，连接照旧能用；[message] 是电脑给的英文原因。 */
data class FilesFailure(val kind: FailureKind, override val message: String) : Exception(message)

/** 一条管理电脑上的文件的连接，真的是 [FilesConnection]，测试换成假的。 */
interface FileService {
    /** 列目录，[path] 为空时列家目录。 */
    suspend fun list(path: String?): FileListing

    /** 读文件的前 [max] 个字节。 */
    suspend fun read(path: String, max: Long): FileContent

    /** 把整个文件一块块写进 [output]，不整个读进内存；[output] 由调用方关。 */
    suspend fun download(path: String, output: OutputStream, progress: FilesProgress? = null)

    /** 把 [data] 写成电脑上 [dir] 下的 [name]，回写好后的版本。 */
    suspend fun write(data: ByteArray, dir: String, name: String, mode: WriteMode): FileVersion

    /** 从手机上的 [file] 一块块读着传成电脑上 [dir] 下的 [name]，不整个读进内存，回写好后的版本。 */
    suspend fun upload(file: File, dir: String, name: String, mode: WriteMode, progress: FilesProgress? = null): FileVersion

    suspend fun create(dir: String, name: String, isDir: Boolean)

    suspend fun rename(path: String, name: String)

    /** 移到电脑的废纸篓。 */
    suspend fun trash(path: String)

    fun close()
}

/**
 * 管理一台电脑上的文件的连接：找地址、TLS、门禁、`files_hello`，等到电脑的 `ready`。之后一问一答，同时调的几个请求排着队
 * 一件件办。传大文件时另开一条，取消就 [close]。
 */
class FilesConnection private constructor(
    private val transport: FrameTransport,
    /** 读电脑回话用的；`ready` 之后已经收到、还没切成帧的字节在它里面。 */
    private val reader: FrameReader,
) : FileService {
    private val lock = Mutex()

    override suspend fun list(path: String?): FileListing = request {
        when (val reply = ask(FilesClientMsg.List(path))) {
            is FilesHostMsg.Listing -> FileListing(reply.path, reply.parent, reply.entries, reply.truncated)
            else -> throw unexpected()
        }
    }

    override suspend fun read(path: String, max: Long): FileContent = request {
        val buffer = ByteArrayOutputStream()
        val (size, version) = receive(path, max, buffer, null)
        FileContent(buffer.toByteArray(), size, version)
    }

    override suspend fun download(path: String, output: OutputStream, progress: FilesProgress?) {
        request { receive(path, Long.MAX_VALUE, output, progress) }
    }

    override suspend fun write(data: ByteArray, dir: String, name: String, mode: WriteMode): FileVersion =
        request { send(ByteArrayInputStream(data), data.size.toLong(), dir, name, mode, null) }

    override suspend fun upload(file: File, dir: String, name: String, mode: WriteMode, progress: FilesProgress?): FileVersion {
        val (input, length) = withContext(Dispatchers.IO) { FileInputStream(file) to file.length() }
        return input.use { request { send(it, length, dir, name, mode, progress) } }
    }

    override suspend fun create(dir: String, name: String, isDir: Boolean) =
        request { expectDone(ask(FilesClientMsg.Create(dir, name, isDir))) }

    override suspend fun rename(path: String, name: String) = request { expectDone(ask(FilesClientMsg.Rename(path, name))) }

    override suspend fun trash(path: String) = request { expectDone(ask(FilesClientMsg.Trash(path))) }

    override fun close() {
        transport.close()
    }

    /** 排队办一件；出了 [FilesFailure] 以外的错，连接上的帧已经对不齐了，关掉。 */
    private suspend fun <T> request(body: suspend () -> T): T = lock.withLock {
        try {
            body()
        } catch (failure: FilesFailure) {
            throw failure
        } catch (error: Throwable) {
            transport.close()
            throw error
        }
    }

    private suspend fun ask(message: FilesClientMsg): FilesHostMsg {
        transport.send(Frame.control(message).encoded())
        return reply()
    }

    /** 下一条回话；`failed` 换成 [FilesFailure] 抛出。 */
    private suspend fun reply(): FilesHostMsg {
        val message = withLinkTimeout(replyTimeout, onTimeout = transport::close) {
            reader.nextControl().message(FilesHostMsg.serializer())
        }
        if (message is FilesHostMsg.Failed) throw FilesFailure(message.kind, message.message)
        return message
    }

    /** 发 `read`，把随后的内容一块块写进 [output]，回整个文件的大小和版本。 */
    private suspend fun receive(path: String, max: Long, output: OutputStream, progress: FilesProgress?): Pair<Long, FileVersion> {
        val content = ask(FilesClientMsg.Read(path, max)) as? FilesHostMsg.Content ?: throw unexpected()
        var received = 0L
        while (received < content.len) {
            val frame = withLinkTimeout(replyTimeout, onTimeout = transport::close) { reader.next() }
            if (frame.kind != FrameKind.Media || frame.channel != 0u) {
                throw LinkFailure.ProtocolViolation("a ${frame.kind} frame came in the middle of a file")
            }
            received += frame.payload.size
            if (received > content.len) throw LinkFailure.ProtocolViolation("the computer sent more than it announced")
            withContext(Dispatchers.IO) { output.write(frame.payload) }
            progress?.invoke(received, content.len)
        }
        return content.size to content.version
    }

    /** 报长度，一块块发内容，再等电脑回话。 */
    private suspend fun send(
        input: InputStream,
        length: Long,
        dir: String,
        name: String,
        mode: WriteMode,
        progress: FilesProgress?,
    ): FileVersion {
        // 电脑要把超限的内容收完才回绝，在这里先拦下，省得白传。
        val limit = if (mode is WriteMode.Edit) maxEditBytes else maxWriteBytes
        if (length > limit) throw FilesFailure(FailureKind.TooLarge, "$length bytes is over $limit")
        transport.send(Frame.control(FilesClientMsg.Write(dir, name, length, mode)).encoded())
        transport.sendMedia(input, length, replyTimeout, progress)
        return (reply() as? FilesHostMsg.Written ?: throw unexpected()).version
    }

    private fun expectDone(reply: FilesHostMsg) {
        if (reply != FilesHostMsg.Done) throw unexpected()
    }

    private fun unexpected() = LinkFailure.ProtocolViolation("the computer's reply does not match the request")

    companion object {
        /** 等一次回话、一块内容各自最多等这么久：电脑合盖睡着时连接不断，不设上限就一直等下去。 */
        internal val replyTimeout: Duration = 60.seconds

        /** 连上 [machine] 的文件服务。 */
        suspend fun open(
            machine: MachineRecord,
            keyStore: DeviceKeyStore,
            discovery: HostDiscovery,
            open: TransportOpener = tlsOpener,
            tunnel: TunnelOpener? = irohOpener,
        ): FilesConnection = dial(
            machine,
            keyStore,
            discovery,
            open,
            tunnel,
            handshake = { transport, key -> handshake(transport, machine.deviceId, key) },
            close = { it.close() },
        )

        private suspend fun handshake(transport: FrameTransport, deviceId: String, key: DeviceKey): FilesConnection {
            val hello = Frame.control(FilesClientMsg.FilesHello(filesVersion))
            val (reader, message) = greet(transport, deviceId, key, hello, FilesHostMsg.serializer())
            return when (message) {
                FilesHostMsg.Ready -> FilesConnection(transport, reader)
                is FilesHostMsg.Incompatible -> throw LinkFailure.Incompatible("files version ${message.version}")
                else -> throw LinkFailure.ProtocolViolation("the computer did not say it was ready for files first")
            }
        }
    }
}
