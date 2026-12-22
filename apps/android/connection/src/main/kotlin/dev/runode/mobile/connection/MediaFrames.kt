package dev.runode.mobile.connection

import dev.runode.mobile.protocol.Frame
import dev.runode.mobile.protocol.FrameKind
import java.io.EOFException
import java.io.InputStream
import kotlin.time.Duration
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/** 一帧 [FrameKind.Media] 最多带这么多字节，不超过 `maxFilesFrame` 和 `maxMediaFrame`。 */
internal const val mediaChunkBytes: Int = 256 shl 10

/** 每发这么多块等一次之前的都写出去（[FrameTransport.drain]）。 */
internal const val mediaDrainEvery: Int = 4

/**
 * 从 [input] 读正好 [length] 字节，读一块发一块 [FrameKind.Media] 帧，排着没写出去的不超过 [mediaDrainEvery] 块；等它们写出去
 * 最多 [drainTimeout]，超时关掉连接。没读够 [length] 字节就读完时抛 [EOFException]；[input] 由调用方关。
 */
internal suspend fun FrameTransport.sendMedia(
    input: InputStream,
    length: Long,
    drainTimeout: Duration,
    progress: ((sent: Long, total: Long) -> Unit)?,
) {
    val buffer = ByteArray(mediaChunkBytes)
    var sent = 0L
    var chunks = 0
    while (sent < length) {
        val count = minOf(mediaChunkBytes.toLong(), length - sent).toInt()
        withContext(Dispatchers.IO) { readFully(input, buffer, count) }
        // `encoded` 把载荷拷进新的数组，缓冲区下一块接着用。
        send(Frame(FrameKind.Media, 0u, if (count == buffer.size) buffer else buffer.copyOf(count)).encoded())
        sent += count
        chunks += 1
        if (chunks % mediaDrainEvery == 0) {
            withLinkTimeout(drainTimeout, onTimeout = this::close) { drain() }
        }
        progress?.invoke(sent, length)
    }
}

private fun readFully(input: InputStream, into: ByteArray, count: Int) {
    var filled = 0
    while (filled < count) {
        val read = input.read(into, filled, count - filled)
        if (read < 0) throw EOFException("the file ended ${count - filled} bytes early")
        filled += read
    }
}
