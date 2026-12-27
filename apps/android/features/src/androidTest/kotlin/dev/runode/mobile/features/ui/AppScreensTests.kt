package dev.runode.mobile.features.ui

import android.os.ParcelFileDescriptor
import android.util.Log
import android.view.View
import android.view.WindowInsets
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasScrollToNodeAction
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.unit.dp
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import dev.runode.mobile.connection.HostEvent
import dev.runode.mobile.connection.LinkState
import dev.runode.mobile.connection.MemoryDeviceKeyStore
import dev.runode.mobile.connection.MemoryMachineStore
import dev.runode.mobile.connection.Pairing
import dev.runode.mobile.features.R
import dev.runode.mobile.features.RunodeApp
import dev.runode.mobile.features.model.AppDependencies
import dev.runode.mobile.features.model.AppModel
import dev.runode.mobile.features.model.FakeLink
import dev.runode.mobile.features.model.FakePairing
import dev.runode.mobile.features.model.GatedPairing
import dev.runode.mobile.features.model.PairingModel
import dev.runode.mobile.features.model.Route
import dev.runode.mobile.features.model.UiText
import dev.runode.mobile.features.model.machineRecord
import dev.runode.mobile.features.model.sessionA
import dev.runode.mobile.features.model.sessionB
import dev.runode.mobile.features.model.smallGrid
import dev.runode.mobile.protocol.Agent
import dev.runode.mobile.protocol.AgentKind
import dev.runode.mobile.protocol.AgentState
import dev.runode.mobile.protocol.ClientMsg
import dev.runode.mobile.protocol.HostMsg
import dev.runode.mobile.protocol.PaneLayout
import dev.runode.mobile.protocol.SessionInfo
import dev.runode.mobile.protocol.SessionMeta
import dev.runode.mobile.protocol.TabLayout
import dev.runode.mobile.protocol.WindowLayout
import dev.runode.mobile.protocol.WorkspaceLayout
import dev.runode.mobile.terminal.R as TerminalR
import dev.runode.mobile.terminal.TerminalView
import java.time.Instant
import java.util.Base64
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TestWatcher
import org.junit.runner.Description
import org.junit.runner.RunWith

/** 视图模型只在主线程上用。 */
internal fun <T> onMain(block: suspend CoroutineScope.() -> T): T = runBlocking(Dispatchers.Main, block)

internal const val TIMEOUT_MS = 5_000L

/** 等软键盘弹出、收起的上限：输入法是另一个进程，刚开机的模拟器上第一次弹要好几秒。 */
private const val KEYBOARD_TIMEOUT_MS = 20_000L

/** 一台假电脑上的会话：等你回答的 agent（[sessionA]）和普通的 shell（[sessionB]）。 */
private val waiting = SessionInfo(
    sessionA,
    smallGrid,
    SessionMeta(title = "Fix the build", agent = Agent(AgentKind("claude"), AgentState.Blocked), cwd = "/Users/ethan/dev"),
)
private val shell = SessionInfo(sessionB, smallGrid, SessionMeta(fallbackTitle = "zsh", cwd = "/Users/ethan/dev", foregroundIsShell = true))

/** 等你回答的会话屏幕上的提问。 */
private const val question = " Bash command\n\n   rm -rf build\n   Remove the build directory\n\n Do you want to proceed?\n" +
    " ❯ 1. Yes\n   2. Yes, and don't ask again for rm commands\n   3. No, and tell Claude what to do differently (esc)\n"

/**
 * 测试没过时，把系统那边的输入法、窗口和最前面那个页面的状态逐行记进 logcat：软键盘由系统和输入法两个进程一起弹，
 * 卡在哪一步在 app 里看不到。
 */
class SystemStateOnFailure : TestWatcher() {
    override fun failed(e: Throwable, description: Description) {
        val automation = InstrumentationRegistry.getInstrumentation().uiAutomation
        for (service in listOf("input_method", "window", "activity top")) {
            Log.i("SystemState", "dumpsys $service")
            ParcelFileDescriptor.AutoCloseInputStream(automation.executeShellCommand("dumpsys $service"))
                .bufferedReader().forEachLine { Log.i("SystemState", it) }
        }
    }
}

/** 首页、会话列表、终端页和配对页接上假连接、假配对后的样子和操作。 */
@RunWith(AndroidJUnit4::class)
class AppScreensTests {
    @get:Rule val compose = createComposeRule()

    /** 要在页面关掉之前记，所以排在 [compose] 里层。 */
    @get:Rule(order = 1) val systemState = SystemStateOnFailure()

    private val context = InstrumentationRegistry.getInstrumentation().targetContext
    private val machine = machineRecord(name = "Studio")
    private val link = FakeLink()

    private fun app(pairing: Pairing = FakePairing { machineRecord(name = "Other", fingerprintByte = 2) }): AppModel = onMain {
        val app = AppModel(AppDependencies(MemoryMachineStore(listOf(machine)), MemoryDeviceKeyStore(), pairing, { link }, "Test Phone"))
        app.machineList.load()
        app
    }

    /** 电脑连上，列出两个会话，读回等回答的那个会话的屏幕。 */
    private fun connect(app: AppModel) = onMain {
        val list = assertNotNull(app.sessionList(machine.id))
        list.handle(HostEvent.State(LinkState.Connected("Studio", "192.168.1.20")))
        list.handle(HostEvent.Ready(1u))
        list.handle(HostEvent.Message(HostMsg.SessionList(listOf(waiting, shell))))
        list.handle(HostEvent.Message(HostMsg.ScreenText(sessionA, question, truncated = false)))
        assertNotNull(list.prompts[sessionA])
    }

    private fun pairingLink(): String {
        val encoder = Base64.getUrlEncoder().withoutPadding()
        val fingerprint = encoder.encodeToString(ByteArray(32) { 9 })
        val secret = encoder.encodeToString(ByteArray(32) { 3 })
        val expires = Instant.now().plusSeconds(3600).epochSecond
        return "runode://pair?v=1&name=Studio&fp=$fingerprint&secret=$secret&port=7866&addr=192.168.1.30&exp=$expires"
    }

    @Test fun homeShowsTheWaitingCardWithItsOptions() {
        val app = app()
        connect(app)
        compose.setContent { RunodeApp(app) }
        compose.onNodeWithText("Fix the build").assertIsDisplayed()
        compose.onNodeWithText("Yes, and don't ask again for rm commands").assertIsDisplayed()
        compose.onNodeWithContentDescription(context.getString(R.string.draft_placeholder)).assertExists()
    }

    @Test fun tappingAnOptionSendsItsNumber() {
        val app = app()
        connect(app)
        compose.setContent { RunodeApp(app) }
        link.clearSent()
        compose.onNodeWithText("Yes").performClick()
        compose.waitUntil(TIMEOUT_MS) { link.sent.any { it is ClientMsg.ReadScreen && it.id == sessionA && it.req != null } }
        val read = link.sent.filterIsInstance<ClientMsg.ReadScreen>().first { it.id == sessionA && it.req != null }
        onMain {
            val list = assertNotNull(app.sessionList(machine.id))
            list.handle(HostEvent.Message(HostMsg.ScreenText(sessionA, question, truncated = false, req = read.req)))
        }
        compose.waitUntil(TIMEOUT_MS) {
            link.sent.any { it is ClientMsg.SendKeys && it.id == sessionA && it.keys == listOf("1") }
        }
    }

    @Test fun aSessionInTheListOpensItsTerminal() {
        val app = app()
        connect(app)
        onMain { app.path = listOf(Route.Machine(machine.id)) }
        compose.setContent { RunodeApp(app) }
        compose.onNodeWithText("zsh").performClick()
        compose.waitForIdle()
        assertEquals(Route.Terminal(machine.id, sessionB), onMain { app.path.last() })
        compose.onNodeWithContentDescription(context.getString(R.string.terminal_options)).assertIsDisplayed()
    }

    /** 终端页，它的标签里有两个分屏，显示的是 [sessionA]。 */
    private fun appOnSplitTerminal(): AppModel {
        val app = app()
        connect(app)
        onMain {
            val tab = TabLayout(1u, panes = listOf(PaneLayout(1u, sessionA), PaneLayout(2u, sessionB)))
            val window = WindowLayout(1u, workspaces = listOf(WorkspaceLayout(1u, tabs = listOf(tab))))
            assertNotNull(app.sessionList(machine.id)).handle(HostEvent.Message(HostMsg.Layout(0u, listOf(window))))
            app.path = listOf(Route.Machine(machine.id), Route.Terminal(machine.id, sessionA))
        }
        return app
    }

    /** 键盘开着时切到旁边的分屏，它还开着；离开终端页就收起来，不盖住别的页面。 */
    @Test fun theKeyboardStaysAcrossPanesAndClosesWithTheTerminalPage() {
        val app = appOnSplitTerminal()
        var page: View? = null
        compose.setContent {
            page = LocalView.current
            RunodeApp(app)
        }
        fun keyboardOpen() = onMain { assertNotNull(page).rootWindowInsets.isVisible(WindowInsets.Type.ime()) }
        fun focused() = onMain { assertNotNull(page).rootView.findFocus() as? TerminalView }
        compose.onNodeWithContentDescription(context.getString(TerminalR.string.terminal_key_show_keyboard)).performClick()
        compose.waitUntil(KEYBOARD_TIMEOUT_MS) { keyboardOpen() }
        val first = assertNotNull(focused())

        compose.onNodeWithText("zsh").performClick()
        compose.waitUntil(TIMEOUT_MS) { focused().let { it != null && it !== first } }
        // 输入法换接到新的视图时，系统会把键盘短暂报成没开。
        compose.waitUntil(KEYBOARD_TIMEOUT_MS) { keyboardOpen() }

        compose.onNodeWithContentDescription(context.getString(R.string.action_back)).performClick()
        compose.waitUntil(KEYBOARD_TIMEOUT_MS) { !keyboardOpen() }
    }

    /** 切到旁边的分屏、开着键盘，它结束了：换回原来的分屏，那边接过输入焦点，键盘还开着。 */
    @Test fun theKeyboardStaysWhenThePaneEnds() {
        val app = appOnSplitTerminal()
        var page: View? = null
        compose.setContent {
            page = LocalView.current
            RunodeApp(app)
        }
        fun keyboardOpen() = onMain { assertNotNull(page).rootWindowInsets.isVisible(WindowInsets.Type.ime()) }
        fun focused() = onMain { assertNotNull(page).rootView.findFocus() as? TerminalView }
        compose.onNodeWithText("zsh").performClick()
        compose.waitForIdle()
        compose.onNodeWithContentDescription(context.getString(TerminalR.string.terminal_key_show_keyboard)).performClick()
        compose.waitUntil(KEYBOARD_TIMEOUT_MS) { keyboardOpen() }
        val ended = assertNotNull(focused())

        onMain { assertNotNull(app.terminal(machine.id, sessionB)).handle(HostEvent.Message(HostMsg.Exited(sessionB, 0))) }
        compose.waitUntil(TIMEOUT_MS) { focused().let { it != null && it !== ended } }
        assertEquals(sessionA, onMain { app.shownSession(machine.id, sessionA) })
        // 输入法换接到新的视图时，系统会把键盘短暂报成没开。
        compose.waitUntil(KEYBOARD_TIMEOUT_MS) { keyboardOpen() }
    }

    /** 旁边的分屏也都结束了：留在这页，键盘收起来。 */
    @Test fun theKeyboardClosesWhenTheLastPaneEnds() {
        val app = appOnSplitTerminal()
        var page: View? = null
        compose.setContent {
            page = LocalView.current
            RunodeApp(app)
        }
        fun keyboardOpen() = onMain { assertNotNull(page).rootWindowInsets.isVisible(WindowInsets.Type.ime()) }
        compose.onNodeWithContentDescription(context.getString(TerminalR.string.terminal_key_show_keyboard)).performClick()
        compose.waitUntil(KEYBOARD_TIMEOUT_MS) { keyboardOpen() }

        onMain {
            assertNotNull(app.sessionList(machine.id)).handle(HostEvent.Message(HostMsg.Exited(sessionB, 0)))
            assertNotNull(app.terminal(machine.id, sessionA)).handle(HostEvent.Message(HostMsg.Exited(sessionA, 0)))
        }
        compose.waitUntil(KEYBOARD_TIMEOUT_MS) { !keyboardOpen() }
        assertEquals(sessionA, onMain { app.shownSession(machine.id, sessionA) })
    }

    /** 键盘没开、终端有输入焦点时切到旁边的分屏，焦点跟过去。 */
    @Test fun theFocusFollowsToTheNextPaneWithoutTheKeyboard() {
        val app = appOnSplitTerminal()
        var page: View? = null
        compose.setContent {
            page = LocalView.current
            RunodeApp(app)
        }
        val first = onMain {
            assertNotNull(page).getFocusables(View.FOCUS_DOWN).filterIsInstance<TerminalView>().single().also { it.requestFocus() }
        }

        compose.onNodeWithText("zsh").performClick()
        compose.waitUntil(TIMEOUT_MS) {
            onMain { (assertNotNull(page).rootView.findFocus() as? TerminalView).let { it != null && it !== first } }
        }
    }

    /** 设备名的输入框在设置页最下面：键盘弹出来不盖住它，下面的留白也露着。 */
    @Test fun theKeyboardDoesNotCoverTheDeviceName() {
        val app = app()
        onMain { app.showingSettings = true }
        var page: View? = null
        compose.setContent {
            page = LocalView.current
            RunodeApp(app)
        }
        val field = hasContentDescription(context.getString(R.string.settings_device_name))
        compose.onNode(hasScrollToNodeAction()).performScrollToNode(field)
        compose.onNode(field).performClick()
        compose.waitUntil(KEYBOARD_TIMEOUT_MS) {
            onMain { assertNotNull(page).rootWindowInsets.isVisible(WindowInsets.Type.ime()) }
        }
        val keyboardTop = onMain {
            val root = assertNotNull(page).rootView
            root.height - root.rootWindowInsets.getInsets(WindowInsets.Type.ime()).bottom
        }
        val margin = with(compose.density) { 14.dp.toPx() }
        compose.waitUntil("the field is above the keyboard at $keyboardTop", TIMEOUT_MS) {
            val node = compose.onNode(field).fetchSemanticsNode()
            node.positionInWindow.y + node.size.height + margin <= keyboardTop
        }
    }

    @Test fun aPastedLinkStartsPairingAndTheResultStaysOnScreen() {
        val gate = Channel<Unit>(Channel.UNLIMITED)
        val pairing = GatedPairing(gate)
        val app = app(pairing)
        onMain {
            app.startPairing()
            // 测试里不开相机。
            assertNotNull(app.pairing).scannerUnavailable = UiText.Raw("No camera")
        }
        compose.setContent { RunodeApp(app) }
        compose.onNodeWithText(context.getString(R.string.pairing_paste_link)).performClick()
        compose.onNodeWithContentDescription(context.getString(R.string.pairing_link_field)).performTextInput(pairingLink())
        compose.onNodeWithText(context.getString(R.string.pairing_pair)).performClick()
        compose.waitUntil(TIMEOUT_MS) { onMain { app.pairing?.phase is PairingModel.Phase.Pairing } }
        compose.onNodeWithText(context.getString(R.string.pairing_in_progress, "Studio")).assertIsDisplayed()

        gate.trySend(Unit)
        compose.waitUntil(TIMEOUT_MS) { onMain { app.pairing?.phase is PairingModel.Phase.Paired } }
        compose.onNodeWithText(context.getString(R.string.pairing_done_detail, pairing.machine.name)).assertIsDisplayed()
        // 配好了停在这一页，由用户决定去看会话还是再配一台。
        assertNotNull(onMain { app.pairing })
        compose.onNodeWithText(context.getString(R.string.pairing_view_sessions)).performClick()
        compose.waitForIdle()
        onMain {
            assertNull(app.pairing)
            assertEquals(listOf<Route>(Route.Machine(pairing.machine.id)), app.path)
        }
        assertTrue(onMain { app.machineList.machine(pairing.machine.id) != null })
    }

    @Test fun theFailedPairingOffersToScanAgain() {
        val app = app(FakePairing { throw dev.runode.mobile.connection.LinkFailure.ConnectionFailed("unreachable") })
        onMain {
            app.startPairing()
            assertNotNull(app.pairing).scannerUnavailable = UiText.Raw("No camera")
        }
        compose.setContent { RunodeApp(app) }
        onMain { assertNotNull(app.pairing).linkText = pairingLink() }
        onMain { assertNotNull(app.pairing).submitLink() }
        compose.waitUntil(TIMEOUT_MS) { onMain { app.pairing?.phase is PairingModel.Phase.Failed } }
        compose.onNodeWithText(context.getString(R.string.pairing_scan_again)).performClick()
        compose.waitForIdle()
        assertIs<PairingModel.Phase.Idle>(onMain { assertNotNull(app.pairing).phase })
    }
}
