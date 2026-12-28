package local.yajarvis.audio

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.*
import android.os.SystemClock
import kotlinx.coroutines.*
import local.yajarvis.session.ForegroundAudio
import local.yajarvis.session.Meter
import local.yajarvis.session.Operation
import local.yajarvis.session.Result

class AndroidAudio(private val context: Context) : ForegroundAudio {
    private val manager = context.getSystemService(AudioManager::class.java)
    private var focus: AudioFocusRequest? = null
    private var recorder: AudioRecord? = null
    private var tone: ToneGenerator? = null
    private var job: Job? = null

    private fun permitted() = context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) ==
        PackageManager.PERMISSION_GRANTED

    override fun start(operation: Operation, report: (Result) -> Unit) {
        check(job == null)
        val session = CoroutineScope(Dispatchers.Main.immediate)
        job = session.coroutineContext.job
        session.launch {
            val result = try {
                val request = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT)
                    .setAudioAttributes(AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).build())
                    .setWillPauseWhenDucked(true)
                    .setOnAudioFocusChangeListener { change ->
                        if (session.isActive && change < 0) report(Result.NO_FOCUS)
                    }.build()
                focus = request
                when {
                    manager.requestAudioFocus(request) != AudioManager.AUDIOFOCUS_REQUEST_GRANTED -> Result.NO_FOCUS
                    operation == Operation.MIC -> measure()
                    else -> play()
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: SecurityException) {
                Result.DENIED
            } catch (_: RuntimeException) {
                Result.ERROR
            }
            if (isActive) report(result)
        }
    }

    private suspend fun play(): Result {
        val player = ToneGenerator(AudioManager.STREAM_MUSIC, 25)
        tone = player
        if (!player.startTone(ToneGenerator.TONE_PROP_BEEP, 200)) return Result.ERROR
        delay(250)
        return Result.TONE_END
    }

    private suspend fun measure(): Result {
        if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) return Result.DENIED
        val rate = 16000
        val mono = AudioFormat.CHANNEL_IN_MONO
        val pcm = AudioFormat.ENCODING_PCM_16BIT
        val minimum = AudioRecord.getMinBufferSize(rate, mono, pcm)
        if (minimum <= 0) return Result.ERROR
        val input = AudioRecord(MediaRecorder.AudioSource.MIC, rate, mono, pcm, maxOf(4096, minimum))
        recorder = input
        if (input.state != AudioRecord.STATE_INITIALIZED || !permitted()) return Result.ERROR
        val until = SystemClock.elapsedRealtime() + 3000
        input.startRecording()
        if (input.recordingState != AudioRecord.RECORDSTATE_RECORDING) return Result.ERROR
        val meter = Meter()
        val buffer = ShortArray(1024)
        try {
            while (SystemClock.elapsedRealtime() < until) {
                if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) return Result.DENIED
                val count = input.read(buffer, 0, buffer.size, AudioRecord.READ_NON_BLOCKING)
                if (count < 0) return Result.ERROR
                meter.accept(buffer, count)
                buffer.fill(0)
                delay(15)
            }
            return meter.result
        } finally {
            buffer.fill(0)
        }
    }

    override fun close() {
        job?.cancel()
        job = null
        recorder?.let {
            runCatching { it.stop() }
            runCatching { it.release() }
        }
        recorder = null
        tone?.let {
            runCatching { it.stopTone() }
            runCatching { it.release() }
        }
        tone = null
        focus?.let { runCatching { manager.abandonAudioFocusRequest(it) } }
        focus = null
    }
}
