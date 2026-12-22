package dev.runode.mobile

import android.app.Application
import android.content.Context
import android.os.Build
import android.provider.Settings
import androidx.core.content.edit
import dev.runode.mobile.connection.AndroidKeyStoreDeviceKeys
import dev.runode.mobile.connection.ClientIdentity
import dev.runode.mobile.connection.FileMachineStore
import dev.runode.mobile.connection.FilesConnection
import dev.runode.mobile.connection.HostConnection
import dev.runode.mobile.connection.IrohDialer
import dev.runode.mobile.connection.KeystoreUnlockPasswords
import dev.runode.mobile.connection.MachineRecord
import dev.runode.mobile.connection.MediaConnection
import dev.runode.mobile.connection.NativeIroh
import dev.runode.mobile.connection.NetworkChanges
import dev.runode.mobile.connection.NsdDiscovery
import dev.runode.mobile.connection.RemotePairing
import dev.runode.mobile.connection.ScreenConnection
import dev.runode.mobile.connection.SpeechConnection
import dev.runode.mobile.features.model.AppDependencies
import dev.runode.mobile.features.model.AppLanguage
import dev.runode.mobile.features.model.AppModel
import dev.runode.mobile.features.model.AppPreferences
import dev.runode.mobile.features.model.DefaultsStore
import dev.runode.mobile.features.model.SharedPreferencesDefaults
import dev.runode.mobile.features.model.SystemImagePreparer
import dev.runode.mobile.features.model.SystemVideoPreparer
import java.io.File
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.launch

/**
 * 进程里只有一份 [AppModel]，第一个 Activity 要它时才建（[appModel]）：调试构建带着演示参数启动时建的是演示用的（[DemoComposition]），
 * 不碰真的电脑。推送的通知出不出也问它。
 */
class RunodeApplication : Application() {
    private var model: AppModel? = null

    /** 建好的那份的依赖；演示模式时为空。Activity 往里装要它才能做的事（验证身份）。 */
    var dependencies: AppDependencies? = null
        private set

    /** 设置里的界面语言；[AppModel] 还没建时直接读存着的设置。 */
    val language: AppLanguage
        get() = model?.settings?.preferences?.language ?: preferences().load()?.language ?: AppLanguage.System

    /** 头一次对齐设置和系统的界面语言做过没有（[AppLocales.sync]）。 */
    var languageSynced: Boolean
        get() = getSharedPreferences(DEFAULTS, MODE_PRIVATE).getBoolean(LANGUAGE_SYNCED, false)
        set(value) = getSharedPreferences(DEFAULTS, MODE_PRIVATE).edit { putBoolean(LANGUAGE_SYNCED, value) }

    /** 弹询问框要过通知权限、系统回了话（不管允没允许）。 */
    var notificationsAsked: Boolean
        get() = getSharedPreferences(DEFAULTS, MODE_PRIVATE).getBoolean(NOTIFICATIONS_ASKED, false)
        set(value) = getSharedPreferences(DEFAULTS, MODE_PRIVATE).edit { putBoolean(NOTIFICATIONS_ASKED, value) }

    override fun onCreate() {
        super.onCreate()
        NativeIroh.applicationContext = applicationContext
        IrohDialer.shared.followNetwork(applicationContext)
    }

    /** 进程里的那份 [AppModel]；还没建时按 [demo]（演示参数，为空时是正常启动）建。 */
    fun appModel(demo: String?): AppModel {
        model?.let { return it }
        val made = demo?.let { DemoComposition.make(this, it) } ?: real()
        model = made
        AndroidPushNotifications.shared(this)?.shows = made::showsNotification
        MainScope().launch { made.machineList.load() }
        return made
    }

    private fun real(): AppModel {
        val context: Context = applicationContext
        val keyStore = AndroidKeyStoreDeviceKeys(context)
        val store = FileMachineStore(FileMachineStore.defaultFile(context))
        val discovery = NsdDiscovery(context)
        val network = NetworkChanges(context)
        val defaults = defaults()
        val preferences = preferences()
        val systemName = Settings.Global.getString(contentResolver, Settings.Global.DEVICE_NAME) ?: Build.MODEL
        val dependencies = AppDependencies(
            store = store,
            keyStore = keyStore,
            pairing = RemotePairing(keyStore, discovery),
            makeLink = { machine ->
                HostConnection(
                    machine = machine,
                    keyStore = keyStore,
                    machines = store,
                    discovery = discovery,
                    identity = ClientIdentity(ClientIdentity.mobileBuild, preferences.load()?.deviceName ?: systemName),
                    networkChange = network::await,
                )
            },
            deviceName = systemName,
            recents = DefaultsStore("recentTerminal", defaults),
            preferences = preferences,
            themes = DefaultsStore("theme", defaults),
        )
        dependencies.installPush(context)
        // 连接过程中电脑的地址、iroh 公钥会更新，按存着的最新记录连。
        suspend fun latest(machine: MachineRecord) = store.all().firstOrNull { it.id == machine.id } ?: machine
        dependencies.openScreen = { machine -> ScreenConnection.open(latest(machine), keyStore, discovery) }
        dependencies.openSpeech = { machine -> SpeechConnection.open(latest(machine), keyStore, discovery) }
        dependencies.openMedia = { machine -> MediaConnection.open(latest(machine), keyStore, discovery) }
        dependencies.openFiles = { machine -> FilesConnection.open(latest(machine), keyStore, discovery) }
        dependencies.imagePreparer = SystemImagePreparer
        dependencies.videoPreparer = SystemVideoPreparer(context)
        dependencies.unlockPasswords = KeystoreUnlockPasswords(context)
        dependencies.speechModels = File(noBackupFilesDir, SPEECH_MODELS)
        dependencies.appContext = context
        this.dependencies = dependencies
        return AppModel(dependencies)
    }

    private fun defaults() = SharedPreferencesDefaults(getSharedPreferences(DEFAULTS, MODE_PRIVATE))

    private fun preferences() = DefaultsStore<AppPreferences>("preferences", defaults())

    private companion object {
        const val DEFAULTS = "dev.runode.mobile.defaults"
        const val SPEECH_MODELS = "speech-models"
        const val LANGUAGE_SYNCED = "languageSynced"
        const val NOTIFICATIONS_ASKED = "notificationsAsked"
    }
}
