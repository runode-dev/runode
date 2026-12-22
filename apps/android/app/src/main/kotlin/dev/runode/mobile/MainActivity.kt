package dev.runode.mobile

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.hardware.biometrics.BiometricManager.Authenticators
import android.hardware.biometrics.BiometricPrompt
import android.os.Bundle
import android.os.CancellationSignal
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import dev.runode.mobile.features.AppLocales
import dev.runode.mobile.features.RunodeApp
import dev.runode.mobile.features.model.AppModel
import dev.runode.mobile.features.model.UiText
import dev.runode.mobile.protocol.SessionLink
import java.net.URI
import javax.crypto.Cipher
import kotlin.coroutines.resume
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/**
 * 唯一的 Activity：放 [RunodeApp]，接系统交来的 `runode://` 链接和点开的通知，替界面弹系统的询问框（通知、麦克风权限）
 * 和身份验证。
 */
class MainActivity : ComponentActivity() {
    private lateinit var app: AppModel

    private val permission = registerForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) { answers ->
        // 系统没问成时是空的，不算问过。
        if (NOTIFICATIONS in answers) (application as RunodeApplication).notificationsAsked = true
        permissionReply?.complete(answers.values.singleOrNull() == true)
        permissionReply = null
    }

    /** 问过一次就不再问：系统不肯再弹询问框时，权限页照样看不见地到最前面待一下，吞掉点按。 */
    private val askNotifications: suspend () -> Unit = {
        asking.withLock { if (!(application as RunodeApplication).notificationsAsked) ask(NOTIFICATIONS) }
    }
    private val askMicrophone: suspend () -> Boolean = { asking.withLock { ask(Manifest.permission.RECORD_AUDIO) } }
    private val authenticate: suspend (Cipher, UiText) -> Cipher? = { cipher, reason -> authenticate(cipher, reason) }

    override fun attachBaseContext(newBase: Context) {
        // 这时 Activity 还没拿到 application，从 newBase 取。
        super.attachBaseContext(AppLocales.wrap(newBase, (newBase.applicationContext as RunodeApplication).language))
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        val demo = intent?.getStringExtra(DemoComposition.EXTRA)
        val application = application as RunodeApplication
        app = application.appModel(demo)
        val settings = app.settings
        AppLocales.sync(this, settings.preferences.language, application.languageSynced) {
            application.languageSynced = true
        }?.let { language -> settings.preferences = settings.preferences.copy(language = language) }
        AndroidPushNotifications.shared(this)?.askPermission = askNotifications
        app.dictation.requestPermission = askMicrophone
        application.dependencies?.authenticate = authenticate
        if (savedInstanceState == null) {
            handle(intent)
            if (demo != null) DemoComposition.open(app, demo)
        }
        setContent { RunodeApp(app) }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handle(intent)
    }

    override fun onDestroy() {
        // 不是重建时，询问框跟着这个 Activity 没了，等着的那次当作没允许，下次要时再问。
        if (!isChangingConfigurations) {
            permissionReply?.complete(false)
            permissionReply = null
        }
        AndroidPushNotifications.shared(this)?.let { if (it.askPermission === askNotifications) it.askPermission = null }
        if (app.dictation.requestPermission === askMicrophone) app.dictation.requestPermission = null
        (application as RunodeApplication).dependencies?.let { if (it.authenticate === authenticate) it.authenticate = null }
        super.onDestroy()
    }

    /** 系统交来的 `runode://` 链接，或者点开了推送通知（带着电脑和会话）。 */
    private fun handle(intent: Intent?) {
        intent ?: return
        intent.data?.let { uri ->
            runCatching { URI(uri.toString()) }.getOrNull()?.let(app::open)
            return
        }
        val machine = intent.getStringExtra(AndroidPushNotifications.EXTRA_MACHINE) ?: return
        val session = intent.getStringExtra(AndroidPushNotifications.EXTRA_SESSION) ?: return
        app.open(SessionLink(mapOf("machine" to machine, "session" to session)) ?: return)
    }

    /** 弹系统的询问框要权限 [name]，交回允没允许；没问成、排到时这个 Activity 已经没了，都当作没允许。拿着 [asking] 调。 */
    private suspend fun ask(name: String): Boolean {
        if (isDestroyed) return false
        val reply = CompletableDeferred<Boolean>()
        permissionReply = reply
        permission.launch(arrayOf(name))
        return reply.await()
    }

    /** 弹系统的身份验证（生物识别或锁屏密码），过了交回解开的 [cipher]；取消、失败时为空。 */
    private suspend fun authenticate(cipher: Cipher, reason: UiText): Cipher? = suspendCancellableCoroutine { continuation ->
        val cancel = CancellationSignal()
        continuation.invokeOnCancellation { cancel.cancel() }
        val prompt = BiometricPrompt.Builder(this)
            .setTitle(reason.resolve(resources))
            .setAllowedAuthenticators(Authenticators.BIOMETRIC_STRONG or Authenticators.DEVICE_CREDENTIAL)
            .build()
        prompt.authenticate(
            BiometricPrompt.CryptoObject(cipher),
            cancel,
            mainExecutor,
            object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                    if (continuation.isActive) continuation.resume(result.cryptoObject?.cipher)
                }

                override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                    if (continuation.isActive) continuation.resume(null)
                }
            },
        )
    }

    private companion object {
        /** 只在 API 33 起要，更早的系统没有这个权限。 */
        @SuppressLint("InlinedApi")
        const val NOTIFICATIONS = Manifest.permission.POST_NOTIFICATIONS

        /** 系统同一时刻只弹一个询问框，还开着时再要的当场落空，所以一个问完再问下一个。 */
        val asking = Mutex()

        /** 在等系统询问框回话的那次要权限。重建 Activity 时询问框还开着，回话交给新的那个，所以不跟着 Activity。 */
        var permissionReply: CompletableDeferred<Boolean>? = null
    }
}
