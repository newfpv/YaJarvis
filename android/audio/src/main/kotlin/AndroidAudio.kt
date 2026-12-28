package local.yajarvis.audio

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.*
import android.os.SystemClock
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit
import local.yajarvis.session.AudioDevice
import local.yajarvis.session.AudioRunner
import local.yajarvis.session.Beeper
import local.yajarvis.session.ForegroundAudio
import local.yajarvis.session.Microphone
import local.yajarvis.session.Release
import local.yajarvis.session.ReleaseGate

/** Android adapter. All calls below run on the shared audio worker, never on the main thread. */
private class AndroidDevice(private val context: Context) : AudioDevice {
    private val manager = context.getSystemService(AudioManager::class.java)

    override fun permitted() = context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) ==
        PackageManager.PERMISSION_GRANTED

    override fun focus(lost: () -> Unit): Release? {
        val request = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT)
            .setAudioAttributes(AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).build())
            .setWillPauseWhenDucked(true)
            .setOnAudioFocusChangeListener { change -> if (change < 0) lost() }
            .build()
        if (manager.requestAudioFocus(request) != AudioManager.AUDIOFOCUS_REQUEST_GRANTED) return null
        return Release {
            check(manager.abandonAudioFocusRequest(request) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED)
        }
    }

    override fun microphone(): Microphone? {
        val rate = 16000
        val mono = AudioFormat.CHANNEL_IN_MONO
        val pcm = AudioFormat.ENCODING_PCM_16BIT
        val minimum = AudioRecord.getMinBufferSize(rate, mono, pcm)
        if (minimum <= 0) return null
        if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            throw SecurityException("RECORD_AUDIO")
        }
        val input = AudioRecord(MediaRecorder.AudioSource.MIC, rate, mono, pcm, maxOf(4096, minimum))
        return object : Microphone {
            override val ready get() = input.state == AudioRecord.STATE_INITIALIZED
            override fun start(): Boolean {
                input.startRecording()
                return input.recordingState == AudioRecord.RECORDSTATE_RECORDING
            }
            override fun read(buffer: ShortArray) =
                input.read(buffer, 0, buffer.size, AudioRecord.READ_NON_BLOCKING)
            override fun stop() {
                if (input.state == AudioRecord.STATE_INITIALIZED) input.stop()
            }
            override fun release() = input.release()
        }
    }

    override fun beeper(): Beeper {
        val player = ToneGenerator(AudioManager.STREAM_MUSIC, 25)
        return object : Beeper {
            override fun play(millis: Int) = player.startTone(ToneGenerator.TONE_PROP_BEEP, millis)
            override fun stop() = player.stopTone()
            override fun release() = player.release()
        }
    }

    override fun now() = SystemClock.elapsedRealtime()
}

/**
 * Creates the foreground audio runner of one Activity. The worker and the release gate are
 * process-wide: a run from a recreated Activity starts only after the previous run released
 * its resources, and a failed release blocks every later run until the process ends.
 */
fun androidAudio(context: Context): ForegroundAudio =
    AudioRunner(AndroidDevice(context.applicationContext), worker, context.mainExecutor, gate)

private val gate = ReleaseGate()

private val worker = ThreadPoolExecutor(1, 1, 5, TimeUnit.SECONDS, LinkedBlockingQueue()) { task ->
    Thread(task, "yajarvis-audio")
}.apply { allowCoreThreadTimeOut(true) }
