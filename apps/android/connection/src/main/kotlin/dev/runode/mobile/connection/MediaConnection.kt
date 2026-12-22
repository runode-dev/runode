package dev.runode.mobile.connection

import dev.runode.mobile.protocol.Frame
import dev.runode.mobile.protocol.MediaClientMsg
import dev.runode.mobile.protocol.MediaHostMsg
import dev.runode.mobile.protocol.maxMediaBytes
import dev.runode.mobile.protocol.mediaVersion
import java.io.ByteArrayInputStream
import java.io.EOFException
import java.io.File
import java.io.FileInputStream
import java.io.InputStream
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/** 发文件的进度：已经交给连接 [sent] 字节，一共 [total] 字节。在调用 [MediaConnection.send] 的协程里报。 */
typealias MediaProgress = (sent: Long, total: Long) -> Unit

/** 收图片和视频的一条连接，真的是 [MediaConnection]，测试换成假的。 */
interface MediaUploader {
    /** 发一个编好的文件的字节，等电脑存好，返回它在电脑上的绝对路径。电脑存不了时抛 [MediaFailure]。 */
    suspend fun send(data: ByteArray, progress: MediaProgress? = null): String

    /** 边读边发 [file]，不整个读进内存，等电脑存好，返回它在电脑上的绝对路径。电脑存不了时抛 [MediaFailure]。 */
    suspend fun send(file: File, progress: MediaProgress? = null): String

    fun close()
}

/**
 * 交给一台电脑图片和视频的连接：找地址、TLS、门禁、`media_hello`，等到电脑的 `ready`。一个一个 [send]，拿回文件在电脑上的
 * 路径；不要了就 [close]。同一时刻只发一个。
 */
class MediaConnection private constructor(
    private val transport: FrameTransport,
    /** 读电脑回话用的；`ready` 之后已经收到、还没切成帧的字节在它里面。 */
    private val reader: FrameReader,
) : MediaUploader {
    override suspend fun send(data: ByteArray, progress: MediaProgress?): String =
        send(ByteArrayInputStream(data), data.size.toLong(), progress)

    override suspend fun send(file: File, progress: MediaProgress?): String {
        val (input, length) = withContext(Dispatchers.IO) { FileInputStream(file) to file.length() }
        return input.use { send(it, length, progress) }
    }

    /**
     * 从 [input] 读正好 [length] 字节发出去，不整个读进内存；[input] 由调用方关。[length] 在 1 到 `maxMediaBytes` 之间：电脑对
     * 空文件回 failed 后断开。没读够 [length] 字节就读完时抛 [EOFException]。
     */
    suspend fun send(input: InputStream, length: Long, progress: MediaProgress? = null): String {
        require(length in 1..maxMediaBytes.toLong()) { "the file has $length bytes, not what the computer takes" }
        try {
            transport.send(Frame.control(MediaClientMsg.Media(length.toUInt())).encoded())
            transport.sendMedia(input, length, saveTimeout, progress)
            return withLinkTimeout(saveTimeout, onTimeout = transport::close) { readSaved() }
        } catch (failure: MediaFailure) {
            throw failure
        } catch (error: Throwable) {
            // 发到一半或等回话时出的错：连接上的帧已经对不齐了。
            transport.close()
            throw error
        }
    }

    private suspend fun readSaved(): String {
        while (true) {
            when (val message = reader.nextControl().message(MediaHostMsg.serializer())) {
                is MediaHostMsg.Saved -> return message.path
                is MediaHostMsg.Failed -> throw MediaFailure(message.reason)
                else -> {}
            }
        }
    }

    override fun close() {
        transport.close()
    }

    companion object {
        /**
         * 等之前的块写出去、发完最后一块后等电脑存好，各最多这么久：电脑合盖睡着时连接不断、socket 写也没有超时，不设上限就一直
         * 等下去。
         */
        internal val saveTimeout: Duration = 120.seconds

        /** 连上 [machine] 收图片和视频的地方。 */
        suspend fun open(
            machine: MachineRecord,
            keyStore: DeviceKeyStore,
            discovery: HostDiscovery,
            open: TransportOpener = tlsOpener,
            tunnel: TunnelOpener? = irohOpener,
        ): MediaConnection = dial(
            machine,
            keyStore,
            discovery,
            open,
            tunnel,
            handshake = { transport, key -> handshake(transport, machine.deviceId, key) },
            close = { it.close() },
        )

        private suspend fun handshake(transport: FrameTransport, deviceId: String, key: DeviceKey): MediaConnection {
            val hello = Frame.control(MediaClientMsg.MediaHello(mediaVersion))
            val (reader, message) = greet(transport, deviceId, key, hello, MediaHostMsg.serializer())
            return when (message) {
                MediaHostMsg.Ready -> MediaConnection(transport, reader)
                is MediaHostMsg.Incompatible -> throw LinkFailure.Incompatible("media version ${message.version}")
                else -> throw LinkFailure.ProtocolViolation("the computer did not say it was ready for media first")
            }
        }
    }
}

/** 电脑回了存不了这个文件；[reason] 是电脑给的英文原因。 */
data class MediaFailure(val reason: String) : Exception("the computer could not save the file: $reason")
