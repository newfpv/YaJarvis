package local.yajarvis.kotlin.app

import android.Manifest
import android.content.ClipData
import android.content.ClipboardManager
import android.content.pm.PackageManager
import android.os.Bundle
import android.os.Process
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.dp
import local.yajarvis.audio.androidAudio
import local.yajarvis.session.Event
import local.yajarvis.session.Operation
import local.yajarvis.session.Session
import local.yajarvis.session.Stop
import local.yajarvis.session.State
import local.yajarvis.session.Result

class MainActivity : ComponentActivity() {
    private var state by mutableStateOf(State())
    private var granted by mutableStateOf(false)
    private var resumed = false
    private val request = registerForActivityResult(ActivityResultContracts.RequestPermission()) {
        granted = allowed()
        dispatch(Event.Permission(granted))
    }

    private fun allowed() = checkSelfPermission(Manifest.permission.RECORD_AUDIO) ==
        PackageManager.PERMISSION_GRANTED

    private lateinit var session: Session

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // The session reads the process-wide release gate, so a recreated Activity shows a retained failure.
        session = Session(
            audio = androidAudio(this),
            foreground = { resumed && hasWindowFocus() },
            request = { request.launch(Manifest.permission.RECORD_AUDIO) },
            render = {
                state = it
                granted = allowed()
            }
        )
        setContent {
            BackHandler(enabled = state.operation != null) { interrupt(Stop.BACK) }
            AudioScreen(state, granted, ::dispatch, ::closeProcess) {
                getSystemService(ClipboardManager::class.java)
                    .setPrimaryClip(ClipData.newPlainText("YaJarvis", state.summary))
                Toast.makeText(this, "Статус скопирован", Toast.LENGTH_SHORT).show()
            }
        }
    }

    /**
     * The only recovery after an unconfirmed release. The end of the process makes the platform
     * drop the recorder, the tone and the audio focus of this app, and a new process starts with a clear gate.
     */
    private fun closeProcess() {
        finishAndRemoveTask()
        Process.killProcess(Process.myPid())
    }

    private fun dispatch(event: Event): Unit = session.dispatch(event)

    private fun interrupt(reason: Stop) {
        dispatch(Event.Interrupt(reason))
    }

    override fun onResume() {
        super.onResume()
        resumed = true
        granted = allowed()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus) interrupt(Stop.WINDOW) else granted = allowed()
    }

    override fun onPause() {
        resumed = false
        interrupt(Stop.PAUSE)
        super.onPause()
    }

    override fun onStop() {
        interrupt(Stop.BACKGROUND)
        super.onStop()
    }

    override fun onDestroy() {
        session.close()
        super.onDestroy()
    }
}

@Composable
private fun AudioScreen(
    state: State,
    granted: Boolean,
    send: (Event) -> Unit,
    exit: () -> Unit,
    copy: () -> Unit
) {
    val idle = state.idle
    val caption = when (state.operation) {
        Operation.MIC -> "Проверяю микрофон…"
        Operation.TONE -> "Воспроизвожу тон…"
        null -> if (state.releasing) "Освобождаю аудио…" else when (state.result) {
            Result.READY -> if (granted) "Готов к проверке" else "Нужен доступ к микрофону"
            Result.DENIED -> "Нет доступа к микрофону"
            Result.STOPPED -> "Остановлено"
            Result.SIGNAL -> "Есть сигнал"
            Result.ZERO_PCM -> "Только нули · проверь mute"
            Result.NO_DATA -> "Нет данных от микрофона"
            Result.NO_FOCUS -> "Нет аудиофокуса"
            Result.TONE_END -> "Тон завершён"
            Result.ERROR -> "Аудио недоступно"
            Result.RELEASE_FAILED -> "Аудио не освобождено"
        }
    }
    MaterialTheme(colorScheme = darkColorScheme(primary = Color(0xFF68E3C6), background = Color(0xFF102231))) {
        Surface(Modifier.fillMaxSize()) {
            Column(
                Modifier.safeDrawingPadding().verticalScroll(rememberScrollState()).padding(24.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(14.dp, Alignment.CenterVertically)
            ) {
                Text("Ярвис   /   Аудио 0.1", color = MaterialTheme.colorScheme.primary)
                Text(caption, style = MaterialTheme.typography.headlineMedium)
                if (idle) {
                    Button({ send(Event.Mic(granted)) }, Modifier.heightIn(min = 56.dp)) {
                        Text(if (granted) "Проверить микрофон · 3 с" else "Разрешить микрофон")
                    }
                    OutlinedButton({ send(Event.Tone) }) { Text("Проиграть тон") }
                } else if (state.operation != null) {
                    Button({ send(Event.Interrupt(Stop.USER)) }, Modifier.heightIn(min = 56.dp)) {
                        Text("Стоп")
                    }
                } else if (state.blocked && !state.releasing) {
                    Text("Микрофон, тон или аудиофокус могли остаться занятыми. Новые проверки заблокированы до закрытия приложения.")
                    Button(exit, Modifier.heightIn(min = 56.dp)) { Text("Закрыть приложение") }
                }
                TextButton(copy, enabled = state.operation == null && !state.releasing) { Text("Скопировать статус · ${state.summary}") }
                Text("Без сохранения звука. Распознавание речи и ядро YaJarvis не подключены.")
            }
        }
    }
}
