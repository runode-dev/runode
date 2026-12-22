package dev.runode.mobile.features.model

import android.content.SharedPreferences
import androidx.core.content.edit
import kotlinx.serialization.KSerializer
import kotlinx.serialization.json.Json
import kotlinx.serialization.serializer

/** 按键存字符串的地方：App 里是 [SharedPreferencesDefaults]，测试和演示模式用 [MemoryDefaults]。 */
interface Defaults {
    fun string(key: String): String?

    fun setString(key: String, value: String?)
}

/** 存在 SharedPreferences 里。 */
class SharedPreferencesDefaults(private val preferences: SharedPreferences) : Defaults {
    override fun string(key: String): String? = preferences.getString(key, null)

    override fun setString(key: String, value: String?) {
        preferences.edit { if (value == null) remove(key) else putString(key, value) }
    }
}

/** 只记在内存里，进程结束就没了。 */
class MemoryDefaults : Defaults {
    private val values = mutableMapOf<String, String>()

    override fun string(key: String): String? = synchronized(values) { values[key] }

    override fun setString(key: String, value: String?) {
        synchronized(values) { if (value == null) values.remove(key) else values[key] = value }
    }
}

/**
 * 存成 JSON 记在 [Defaults] 里的一份值：上次打开的终端、设置、上次用的主题各一份，里面都没有秘密。读不出来（没存过、
 * 格式变了）时为空；缺了的字段按默认值读，多出来的字段不管。
 */
class DefaultsStore<Value>(
    private val key: String,
    private val serializer: KSerializer<Value>,
    private val defaults: Defaults = MemoryDefaults(),
) {
    fun load(): Value? = defaults.string(key)?.let { runCatching { json.decodeFromString(serializer, it) }.getOrNull() }

    fun save(value: Value) {
        defaults.setString(key, runCatching { json.encodeToString(serializer, value) }.getOrNull())
    }

    companion object {
        private val json = Json {
            ignoreUnknownKeys = true
            coerceInputValues = true
        }

        inline operator fun <reified Value> invoke(key: String, defaults: Defaults = MemoryDefaults()) =
            DefaultsStore(key, serializer<Value>(), defaults)
    }
}
