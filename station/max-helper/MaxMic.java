import android.media.AudioFormat;
import android.media.AudioRecord;
import android.media.MediaRecorder;

import java.io.BufferedOutputStream;
import java.io.FileDescriptor;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.OutputStream;

/**
 * Микрофонный помощник Джарвиса для Яндекс Станции Макс (yandexstation_2, Android 9).
 * Запускается jarvisd из root через /system/bin/app_process (CLASSPATH=helper.dex).
 * Захватывает 16 каналов ALSA HAL (VQE-обработанные и сырые микрофоны) и пишет
 * выбранные каналы в stdout как interleaved s16le 48 кГц; jarvisd децимирует до 16 кГц.
 *
 * Подход к захвату через AudioRecord + setChannelIndexMask задокументирован в открытой
 * вики Yandex Station Extended (hackalice.me, «Станция Макс»); реализация самостоятельная.
 */
public final class MaxMic {

    static final int RATE = 48000;
    /** Все 16 каналов HAL: 0 — усиленный omni, 1 — vqe_0, 2 — vqe_bnr, 3..10 — сырые микрофоны. */
    static final int CHANNEL_MASK = 0xffff;
    /** Каналы, уходящие в stdout: vqe_0 и vqe_bnr (как у распознавания стока), + сырой канал 3. */
    static final int[] OUT_CHANNELS = {1, 2, 3};
    static final int CHUNK_FRAMES = RATE / 50; // 20 мс

    public static void main(String[] args) {
        if (args.length == 1 && args[0].equals("--version")) {
            System.out.println("max-helper 1.0");
            return;
        }
        android.os.Looper.prepareMainLooper();
        // Android 9 AudioRecord JNI требует непустой opPackageName у ActivityThread.
        fillActivityThread();
        int minMono = AudioRecord.getMinBufferSize(RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
        AudioRecord rec;
        try {
            rec = new AudioRecord.Builder()
                    .setAudioSource(MediaRecorder.AudioSource.MIC)
                    .setAudioFormat(new AudioFormat.Builder()
                            .setSampleRate(RATE)
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setChannelIndexMask(CHANNEL_MASK)
                            .build())
                    .setBufferSizeInBytes(Math.max(8 * minMono, 2 * RATE / 10 * Short.BYTES * countBits(CHANNEL_MASK)))
                    .build();
        } catch (UnsupportedOperationException | IllegalArgumentException e) {
            System.err.println("AudioRecord: " + e.getMessage());
            System.exit(1);
            return;
        }
        try {
            rec.startRecording();
            if (rec.getRecordingState() != AudioRecord.RECORDSTATE_RECORDING) {
                System.err.println("AudioRecord: startRecording failed");
                System.exit(1);
                return;
            }
            OutputStream out = new BufferedOutputStream(new FileOutputStream(FileDescriptor.out),
                    CHUNK_FRAMES * OUT_CHANNELS.length * 2);
            short[] frames = new short[CHUNK_FRAMES * countBits(CHANNEL_MASK)];
            byte[] picked = new byte[CHUNK_FRAMES * OUT_CHANNELS.length * 2];
            while (true) {
                int n = rec.read(frames, 0, frames.length);
                if (n < 0) {
                    System.err.println("AudioRecord: read error " + n);
                    System.exit(1);
                    return;
                }
                if (n == 0) {
                    continue;
                }
                int len = extract(frames, n, picked);
                try {
                    out.write(picked, 0, len);
                    out.flush();
                } catch (IOException e) {
                    return; // jarvisd закрыл канал — штатное завершение
                }
            }
        } finally {
            rec.release();
        }
    }

    /** Выбор каналов OUT_CHANNELS из interleaved-кадра. */
    static int extract(short[] frames, int samples, byte[] out) {
        int channels = countBits(CHANNEL_MASK);
        int len = 0;
        for (int f = 0; f + channels <= samples; f += channels) {
            for (int c : OUT_CHANNELS) {
                short v = frames[f + c];
                out[len++] = (byte) v;
                out[len++] = (byte) (v >> 8);
            }
        }
        return len;
    }

    static int countBits(int x) {
        return Integer.bitCount(x);
    }

    /** AudioRecord Android 9 падает на null ActivityThread.currentOpPackageName; подставляем оболочку. */
    private static void fillActivityThread() {
        try {
            Class<?> atClass = Class.forName("android.app.ActivityThread");
            java.lang.reflect.Constructor<?> ctor = atClass.getDeclaredConstructor();
            ctor.setAccessible(true);
            Object at = ctor.newInstance();
            java.lang.reflect.Field current = atClass.getDeclaredField("sCurrentActivityThread");
            current.setAccessible(true);
            current.set(null, at);
            android.content.Context app = new android.app.Application();
            java.lang.reflect.Field base = android.content.ContextWrapper.class.getDeclaredField("mBase");
            base.setAccessible(true);
            base.set(app, new ShellContext());
            java.lang.reflect.Field initial = atClass.getDeclaredField("mInitialApplication");
            initial.setAccessible(true);
            initial.set(at, app);
        } catch (ReflectiveOperationException e) {
            System.err.println("ActivityThread: " + e);
        }
    }

    private static final class ShellContext extends android.content.ContextWrapper {
        ShellContext() {
            super(null);
        }

        @Override
        public String getPackageName() {
            return "com.android.shell";
        }

        // Скрытый в публичном android.jar API (есть в framework Android 9):
        // AudioRecord зовёт именно его; без перекрытия — NPE на null mBase.
        public String getOpPackageName() {
            return "com.android.shell";
        }

        @Override
        public android.content.Context getApplicationContext() {
            return this;
        }
    }
}
