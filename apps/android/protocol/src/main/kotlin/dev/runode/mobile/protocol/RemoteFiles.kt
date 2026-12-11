package dev.runode.mobile.protocol

import kotlinx.serialization.Serializable
import kotlinx.serialization.builtins.ListSerializer
import kotlinx.serialization.builtins.serializer
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject

/**
 * 管理电脑上的文件的这套消息的版本，要等于宿主的 `runode_protocol::remote_files::FILES_VERSION`，否则电脑回
 * `Incompatible` 后断开。
 */
const val filesVersion: UInt = 1u

/**
 * 一帧 [FrameKind.Media] 的载荷最多这么多字节，要等于宿主的 `runode_protocol::remote_files::MAX_FILES_FRAME`，
 * 否则手机发的帧可能超了电脑的上限，被电脑断开。
 */
const val maxFilesFrame: Int = 1 shl 20

/** 上传的文件最多这么多字节，要等于宿主的 `runode_protocol::remote_files::MAX_WRITE_BYTES`。 */
const val maxWriteBytes: Long = 4L shl 30

/** 存改过的文本最多这么多字节，要等于宿主的 `runode_protocol::remote_files::MAX_EDIT_BYTES`。 */
const val maxEditBytes: Long = 8L shl 20

/** 文件的大小和修改时间（Unix 毫秒），两个都相等就当文件没变过。 */
data class FileVersion(val size: Long, val modifiedMs: Long) {
    internal fun toJson(): JsonObject = buildJsonObject {
        put("size", JsonPrimitive(size))
        put("modified_ms", JsonPrimitive(modifiedMs))
    }

    internal companion object {
        fun fromJson(element: JsonElement): FileVersion {
            val c = element.asObject("file version")
            return FileVersion(c.required("size", Long.serializer()), c.required("modified_ms", Long.serializer()))
        }
    }
}

/** 目录里的一项。[path] 是电脑上的绝对路径，按电脑的写法；指向目录的符号链接也算目录。 */
@Serializable(with = FileEntrySerializer::class)
data class FileEntry(
    val name: String,
    val path: String,
    val isDir: Boolean,
    /** 文件的字节数，目录为 0。 */
    val size: Long,
    /** 修改时间（Unix 毫秒），读不到时为 0。 */
    val modifiedMs: Long,
)

internal object FileEntrySerializer : DecodeOnlySerializer<FileEntry>("FileEntry") {
    override fun fromJson(element: JsonElement): FileEntry {
        val c = element.asObject("file entry")
        return FileEntry(
            name = c.string("name"),
            path = c.string("path"),
            isDir = c.bool("is_dir"),
            size = c.required("size", Long.serializer()),
            modifiedMs = c.required("modified_ms", Long.serializer()),
        )
    }
}

/** [FilesClientMsg.Write] 怎么对待已有的同名文件。 */
sealed class WriteMode {
    /** 只新建，已经有了时电脑回 [FailureKind.Exists]。 */
    data object New : WriteMode()

    /** 有了就整个换掉。 */
    data object Replace : WriteMode()

    /** 存改过的文本：文件现在的版本要还是读的时候拿到的 [version]，不然电脑回 [FailureKind.Changed]。 */
    data class Edit(val version: FileVersion) : WriteMode()
}

/** 手机发给电脑的消息。一次发一个请求，等电脑回话再发下一个；文件的内容另由 [FrameKind.Media] 帧带着。 */
@Serializable(with = FilesClientMsgSerializer::class)
sealed class FilesClientMsg {
    /** 过了门禁后的第一条，这条连接就接到电脑的文件服务。 */
    data class FilesHello(val version: UInt) : FilesClientMsg()

    /** 列目录，[path] 为空时列家目录。回 [FilesHostMsg.Listing]。 */
    data class List(val path: String?) : FilesClientMsg()

    /** 读普通文件的前 [max] 个字节。回 [FilesHostMsg.Content]，随后是内容帧。 */
    data class Read(val path: String, val max: Long) : FilesClientMsg()

    /** 随后发 [len] 字节的内容帧，写成 [dir] 下的 [name]。回 [FilesHostMsg.Written]。 */
    data class Write(val dir: String, val name: String, val len: Long, val mode: WriteMode) : FilesClientMsg()

    /** 在 [dir] 下新建空文件或目录 [name]。回 [FilesHostMsg.Done]。 */
    data class Create(val dir: String, val name: String, val isDir: Boolean) : FilesClientMsg()

    /** 把 [path] 改名成同一目录下的 [name]。回 [FilesHostMsg.Done]。 */
    data class Rename(val path: String, val name: String) : FilesClientMsg()

    /** 把 [path] 移到电脑的废纸篓。回 [FilesHostMsg.Done]。 */
    data class Trash(val path: String) : FilesClientMsg()
}

internal object FilesClientMsgSerializer : EncodeOnlySerializer<FilesClientMsg>("FilesClientMsg") {
    override fun toJson(value: FilesClientMsg): JsonElement = when (value) {
        is FilesClientMsg.FilesHello -> typed("files_hello") { putUInt("version", value.version) }
        is FilesClientMsg.List -> typed("list") { put("path", value.path?.let(::JsonPrimitive) ?: JsonNull) }
        is FilesClientMsg.Read -> typed("read") {
            put("path", JsonPrimitive(value.path))
            put("max", JsonPrimitive(value.max))
        }
        is FilesClientMsg.Write -> typed("write") {
            put("dir", JsonPrimitive(value.dir))
            put("name", JsonPrimitive(value.name))
            put("len", JsonPrimitive(value.len))
            put(
                "mode",
                when (val mode = value.mode) {
                    WriteMode.New -> buildJsonObject { put("kind", JsonPrimitive("new")) }
                    WriteMode.Replace -> buildJsonObject { put("kind", JsonPrimitive("replace")) }
                    is WriteMode.Edit -> buildJsonObject {
                        put("kind", JsonPrimitive("edit"))
                        put("version", mode.version.toJson())
                    }
                },
            )
        }
        is FilesClientMsg.Create -> typed("create") {
            put("dir", JsonPrimitive(value.dir))
            put("name", JsonPrimitive(value.name))
            put("is_dir", JsonPrimitive(value.isDir))
        }
        is FilesClientMsg.Rename -> typed("rename") {
            put("path", JsonPrimitive(value.path))
            put("name", JsonPrimitive(value.name))
        }
        is FilesClientMsg.Trash -> typed("trash") { put("path", JsonPrimitive(value.path)) }
    }
}

/** 电脑办不了一个请求的种类，按它挑提示；别的情况看消息里的原因。 */
@Serializable(with = FailureKindSerializer::class)
enum class FailureKind(val wireName: String) {
    NotFound("not_found"),
    Exists("exists"),

    /** 存改过的文本时，文件在读过以后被改过。 */
    Changed("changed"),
    TooLarge("too_large"),

    /** 名字是空的、带分隔符，或者是 `.`、`..`。 */
    BadName("bad_name"),
    Other("other"),

    /** 这个 app 不认识的种类。 */
    Unknown("unknown"),
}

internal object FailureKindSerializer : WireNameSerializer<FailureKind>(
    "FailureKind",
    known = FailureKind.entries,
    wireName = FailureKind::wireName,
    unknown = { FailureKind.Unknown },
)

/** 电脑发给手机的消息。 */
@Serializable(with = FilesHostMsgSerializer::class)
sealed class FilesHostMsg {
    /** 握手后的第一条。 */
    data object Ready : FilesHostMsg()

    /** 电脑的版本和这个 app 不同，随后断开。 */
    data class Incompatible(val version: UInt) : FilesHostMsg()

    /**
     * 回 [FilesClientMsg.List]：实际列的目录、它的上一级（已经是根时为空）、目录里的项（目录在前，按名字排好），
     * 以及是不是多得没列全。
     */
    data class Listing(
        val path: String,
        val parent: String?,
        val entries: kotlin.collections.List<FileEntry>,
        val truncated: Boolean,
    ) : FilesHostMsg()

    /** 回 [FilesClientMsg.Read]：随后的内容帧带着文件的前 [len] 个字节，[size] 是整个文件的字节数。 */
    data class Content(val len: Long, val size: Long, val version: FileVersion) : FilesHostMsg()

    /** 回 [FilesClientMsg.Write]：写好了，文件现在的版本。 */
    data class Written(val version: FileVersion) : FilesHostMsg()

    /** 回 [FilesClientMsg.Create]、[FilesClientMsg.Rename]、[FilesClientMsg.Trash]。 */
    data object Done : FilesHostMsg()

    /** 办不了，[message] 是给人看的英文。 */
    data class Failed(val kind: FailureKind, val message: String) : FilesHostMsg()

    /** 这个 app 不认识的消息。 */
    data object Unknown : FilesHostMsg()
}

internal object FilesHostMsgSerializer : DecodeOnlySerializer<FilesHostMsg>("FilesHostMsg") {
    override fun fromJson(element: JsonElement): FilesHostMsg {
        val c = element.asObject("files message")
        return when (c.type()) {
            "ready" -> FilesHostMsg.Ready
            "incompatible" -> FilesHostMsg.Incompatible(c.uint("version"))
            "listing" -> FilesHostMsg.Listing(
                path = c.string("path"),
                parent = c.optional("parent", String.serializer()),
                entries = c.required("entries", ListSerializer(FileEntrySerializer)),
                truncated = c.optional("truncated", Boolean.serializer()) ?: false,
            )
            "content" -> FilesHostMsg.Content(
                len = c.required("len", Long.serializer()),
                size = c.required("size", Long.serializer()),
                version = FileVersion.fromJson(c.getValue("version")),
            )
            "written" -> FilesHostMsg.Written(FileVersion.fromJson(c.getValue("version")))
            "done" -> FilesHostMsg.Done
            "failed" -> FilesHostMsg.Failed(c.required("kind", FailureKindSerializer), c.string("message"))
            else -> FilesHostMsg.Unknown
        }
    }
}
