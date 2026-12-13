package dev.yajarvis.maxaudio;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.Service;
import android.content.Intent;
import android.media.AudioFormat;
import android.media.AudioRecord;
import android.media.MediaRecorder;
import android.net.LocalSocket;
import android.net.LocalSocketAddress;
import android.os.IBinder;
import android.os.SystemClock;
import android.util.Log;
import java.io.OutputStream;

public final class MaxAudioService extends Service {
    private static final String TAG = "YAJ_MAX_AUDIO";
    private static final String CHANNEL = "max-audio";
    private static final String SOCKET = "/data/local/yajarvis-max/io/mic.sock";
    private static final int LANES = 16;
    private volatile boolean running;
    private Thread worker;

    @Override public IBinder onBind(Intent intent) {
        return null;
    }

    @Override public int onStartCommand(Intent intent, int flags, int startId) {
        getSystemService(NotificationManager.class).createNotificationChannel(
            new NotificationChannel(CHANNEL, "YaJarvis Max", NotificationManager.IMPORTANCE_LOW));
        startForeground(1, new Notification.Builder(this, CHANNEL)
            .setSmallIcon(android.R.drawable.ic_btn_speak_now)
            .setContentTitle("Микрофон YaJarvis").build());
        if (worker == null) {
            running = true;
            int sampleRate = intent.getIntExtra("sample_rate", 48000);
            int requestedSource = intent.getIntExtra("audio_source", MediaRecorder.AudioSource.MIC);
            int source = requestedSource == MediaRecorder.AudioSource.VOICE_RECOGNITION
                ? MediaRecorder.AudioSource.VOICE_RECOGNITION : MediaRecorder.AudioSource.MIC;
            worker = new Thread(() -> capture(sampleRate == 16000 ? 16000 : 48000, source), "max-microphone");
            worker.start();
        }
        return START_NOT_STICKY;
    }

    @Override public void onDestroy() {
        running = false;
        super.onDestroy();
    }

    private void capture(int sampleRate, int source) {
        // Android needs time to apply foreground capture priority to this process.
        SystemClock.sleep(650);
        AudioRecord record = null;
        try (LocalSocket socket = new LocalSocket(LocalSocket.SOCKET_DGRAM)) {
            socket.connect(new LocalSocketAddress(SOCKET, LocalSocketAddress.Namespace.FILESYSTEM));
            OutputStream output = socket.getOutputStream();
            AudioFormat format = new AudioFormat.Builder().setSampleRate(sampleRate)
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT).setChannelIndexMask(0xffff).build();
            record = new AudioRecord.Builder().setAudioSource(source)
                .setAudioFormat(format).setBufferSizeInBytes(65536).build();
            record.startRecording();
            if (record.getRecordingState() != AudioRecord.RECORDSTATE_RECORDING) {
                throw new IllegalStateException("Recording did not start");
            }
            short[] samples = new short[640];
            byte[] pcm = new byte[320];
            int position = 0;
            boolean ready = false;
            int measured = 0;
            int peak = 0;
            int sampleSum = 0;
            int samplesInSum = 0;
            int decimation = sampleRate / 16000;
            boolean signalSeen = false;
            long firstSignalDeadline = SystemClock.elapsedRealtime() + 1800;
            while (running) {
                if (!signalSeen && SystemClock.elapsedRealtime() > firstSignalDeadline) {
                    throw new IllegalStateException("Recording returned only zeros");
                }
                int count = record.read(samples, 0, samples.length, AudioRecord.READ_NON_BLOCKING);
                if (count < 0 || count % LANES != 0) {
                    throw new IllegalStateException("Invalid audio read: " + count);
                }
                if (count == 0) {
                    SystemClock.sleep(8);
                }
                for (int i = 0; i < count; i += LANES) {
                    sampleSum += samples[i]; // Lane zero carries the VQE output.
                    if (++samplesInSum != decimation) {
                        continue;
                    }
                    int sample = sampleSum / decimation;
                    sampleSum = 0;
                    samplesInSum = 0;
                    signalSeen |= sample != 0;
                    if (measured < 160000) {
                        peak = Math.max(peak, Math.abs(sample));
                        if (++measured % 32000 == 0) {
                            Log.i(TAG, "initial_mic_peak=" + peak);
                            peak = 0;
                        }
                    }
                    pcm[position++] = (byte) sample;
                    pcm[position++] = (byte) (sample >> 8);
                    if (position == pcm.length) {
                        position = 0;
                        if (signalSeen) {
                            output.write(pcm);
                            if (!ready) {
                                Log.i(TAG, "microphone_ready");
                                ready = true;
                            }
                        }
                    }
                }
            }
        } catch (Exception error) {
            Log.e(TAG, "microphone_stopped", error);
        } finally {
            if (record != null) {
                record.release();
            }
            stopSelf();
        }
    }
}
