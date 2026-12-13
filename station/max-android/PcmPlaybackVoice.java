import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioTrack;
import android.net.LocalSocket;
import android.net.LocalSocketAddress;
import android.os.SystemClock;
import java.io.BufferedInputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.util.ArrayDeque;
import java.util.Deque;

public final class PcmPlaybackVoice {
    private static final String SOCKET = "yajarvis-max-voice-level";
    private static final int WINDOW_MS = 20;

    private static final class Window {
        final long endFrame;
        final int mouth;

        Window(long endFrame, int mouth) {
            this.endFrame = endFrame;
            this.mouth = mouth;
        }
    }

    private static final class Meter {
        final Deque<Window> windows = new ArrayDeque<>();
        volatile boolean done;

        synchronized void add(Window window) {
            windows.addLast(window);
            while (windows.size() > 200) windows.removeFirst();
        }

        synchronized int mouthAt(long frame) {
            while (!windows.isEmpty() && windows.getFirst().endFrame <= frame) windows.removeFirst();
            return windows.isEmpty() ? 0 : windows.getFirst().mouth;
        }

        void monitor(AudioTrack track) {
            while (!done) {
                try (LocalSocket socket = new LocalSocket(LocalSocket.SOCKET_DGRAM)) {
                    socket.connect(new LocalSocketAddress(SOCKET, LocalSocketAddress.Namespace.ABSTRACT));
                    OutputStream output = socket.getOutputStream();
                    long previousHead = -1;
                    long lastMovement = 0;
                    while (!done) {
                        long head = Integer.toUnsignedLong(track.getPlaybackHeadPosition());
                        long now = SystemClock.elapsedRealtime();
                        if (head != previousHead) {
                            previousHead = head;
                            lastMovement = now;
                        }
                        output.write(head > 0 && now - lastMovement < 45 ? mouthAt(head) : 0);
                        SystemClock.sleep(WINDOW_MS);
                    }
                    output.write(0);
                } catch (IOException unavailable) {
                    SystemClock.sleep(250);
                }
            }
        }
    }

    private static int amplitude(byte[] data, int length) {
        double energy = 0;
        for (int i = 0; i < length; i += 2) {
            int sample = (short) ((data[i] & 255) | (data[i + 1] << 8));
            energy += (double) sample * sample;
        }
        double rms = Math.sqrt(energy / (length / 2));
        if (rms < 240) return 0;
        if (rms < 950) return 1;
        return rms < 2700 ? 2 : 3;
    }

    public static void main(String[] args) throws Exception {
        int rate = Integer.parseInt(args[0]);
        if (rate < 8000 || rate > 48000) throw new IllegalArgumentException("Invalid PCM sample rate");
        int encoding = AudioFormat.ENCODING_PCM_16BIT;
        int layout = AudioFormat.CHANNEL_OUT_MONO;
        int minimum = AudioTrack.getMinBufferSize(rate, layout, encoding);
        if (minimum <= 0) throw new IllegalStateException("PCM format unavailable");
        AudioTrack track = new AudioTrack.Builder()
            .setAudioAttributes(new AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).build())
            .setAudioFormat(new AudioFormat.Builder().setEncoding(encoding)
                .setSampleRate(rate).setChannelMask(layout).build())
            .setBufferSizeInBytes(Math.max(minimum, rate / 5)).build();
        Meter meter = new Meter();
        Thread levels = new Thread(() -> meter.monitor(track), "speech-level");
        levels.setDaemon(true);
        try {
            if (track.getState() != AudioTrack.STATE_INITIALIZED) throw new IllegalStateException("Playback init failed");
            track.play();
            levels.start();
            BufferedInputStream input = new BufferedInputStream(System.in);
            byte[] data = new byte[rate * 2 * WINDOW_MS / 1000];
            long frames = 0;
            for (;;) {
                int count = 0;
                while (count < data.length) {
                    int got = input.read(data, count, data.length - count);
                    if (got < 0) break;
                    count += got;
                }
                count -= count % 2;
                if (count == 0) break;
                frames += count / 2;
                meter.add(new Window(frames, amplitude(data, count)));
                int offset = 0;
                while (offset < count) {
                    int written = track.write(data, offset, count - offset, AudioTrack.WRITE_BLOCKING);
                    if (written <= 0) throw new IllegalStateException("AudioTrack write returned " + written);
                    offset += written;
                }
            }
            long deadline = SystemClock.elapsedRealtime() + 2000;
            while (Integer.toUnsignedLong(track.getPlaybackHeadPosition()) < frames
                && SystemClock.elapsedRealtime() < deadline) SystemClock.sleep(10);
            if ("1".equals(System.getenv("YAJARVIS_PLAYBACK_CHECK"))) System.err.println("playback_bytes=" + frames * 2);
        } finally {
            meter.done = true;
            levels.join(80);
            track.release();
        }
    }
}
