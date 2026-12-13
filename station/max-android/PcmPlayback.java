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

public final class PcmPlayback {
    private static final class MusicMeter {
        private final int channels;
        private final int window;
        private final double bassWeight;
        private final ArrayDeque<Long> levels = new ArrayDeque<>();
        private int samples;
        private int frameBytes;
        private int sample;
        private long frames;
        private double bass, energy, bassEnergy;

        MusicMeter(int rate, int channels) {
            this.channels = channels;
            window = rate / 50;
            bassWeight = 1 - Math.exp(-2 * Math.PI * 135 / rate);
        }

        void observe(byte[] pcm, int count) {
            for (int i = 0; i < count; i++) {
                int component = frameBytes % 2;
                if (component == 0) {
                    sample += pcm[i] & 255;
                } else {
                    sample += pcm[i] << 8;
                }
                if (++frameBytes != channels * 2) continue;

                double mono = (double) sample / channels;
                bass += bassWeight * (mono - bass);
                energy += mono * mono;
                bassEnergy += bass * bass;
                sample = frameBytes = 0;
                frames++;
                if (++samples == window) {
                    int level = (int) (Math.sqrt(energy / samples) * 255 / 32768);
                    int low = (int) (Math.sqrt(bassEnergy / samples) * 255 / 32768);
                    synchronized (levels) {
                        levels.addLast(frames << 16 | low << 8 | level);
                        if (levels.size() > 200) levels.removeFirst();
                    }
                    samples = 0;
                    energy = bassEnergy = 0;
                }
            }
        }

        private int levelAt(long head) {
            synchronized (levels) {
                while (!levels.isEmpty() && (levels.getFirst() >>> 16) <= head) levels.removeFirst();
                return levels.isEmpty() ? 0 : levels.getFirst().intValue();
            }
        }

        void publish(AudioTrack track) {
            byte[] packet = new byte[2];
            LocalSocketAddress destination = new LocalSocketAddress(
                "yajarvis-max-voice-level", LocalSocketAddress.Namespace.ABSTRACT);
            while (!Thread.currentThread().isInterrupted()) {
                try (LocalSocket socket = new LocalSocket(LocalSocket.SOCKET_DGRAM)) {
                    socket.connect(destination);
                    OutputStream output = socket.getOutputStream();
                    long previousHead = 0;
                    while (!Thread.currentThread().isInterrupted()) {
                        Thread.sleep(20);
                        long head = Integer.toUnsignedLong(track.getPlaybackHeadPosition());
                        if (head == previousHead) continue;
                        previousHead = head;
                        int current = levelAt(head);
                        packet[0] = (byte) current;
                        packet[1] = (byte) (current >>> 8);
                        output.write(packet);
                    }
                } catch (IOException unavailable) {
                    // The ring is optional and its receiver can restart while audio is playing.
                    SystemClock.sleep(350);
                } catch (InterruptedException stopped) {
                    Thread.currentThread().interrupt();
                }
            }
        }
    }

    public static void main(String[] args) throws Exception {
        int rate = Integer.parseInt(args[0]);
        int channels = Integer.parseInt(args[1]);
        if (rate < 8000 || rate > 48000 || (channels != 1 && channels != 2)) {
            throw new IllegalArgumentException("Invalid PCM format");
        }
        int layout = channels == 1 ? AudioFormat.CHANNEL_OUT_MONO : AudioFormat.CHANNEL_OUT_STEREO;
        int encoding = AudioFormat.ENCODING_PCM_16BIT;
        int minimum = AudioTrack.getMinBufferSize(rate, layout, encoding);
        if (minimum <= 0) throw new IllegalStateException("PCM format unavailable");
        AudioTrack track = new AudioTrack.Builder()
            .setAudioAttributes(new AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).build())
            .setAudioFormat(new AudioFormat.Builder().setEncoding(encoding)
                .setSampleRate(rate).setChannelMask(layout).build())
            .setBufferSizeInBytes(Math.max(minimum, rate * channels / 5)).build();
        MusicMeter meter = new MusicMeter(rate, channels);
        Thread meterThread = new Thread(() -> meter.publish(track), "music-ring-level");
        meterThread.setDaemon(true);
        try {
            if (track.getState() != AudioTrack.STATE_INITIALIZED) throw new IllegalStateException("Playback init failed");
            track.play();
            meterThread.start();
            BufferedInputStream input = new BufferedInputStream(System.in);
            byte[] data = new byte[4096];
            long total = 0;
            int count;
            while ((count = input.read(data)) != -1) {
                meter.observe(data, count);
                int offset = 0;
                while (offset < count) {
                    int written = track.write(data, offset, count - offset, AudioTrack.WRITE_BLOCKING);
                    if (written <= 0) throw new IllegalStateException("AudioTrack write returned " + written);
                    offset += written;
                }
                total += count;
            }
            long frames = total / (channels * 2);
            long deadline = SystemClock.elapsedRealtime() + 2000;
            while (Integer.toUnsignedLong(track.getPlaybackHeadPosition()) < frames
                && SystemClock.elapsedRealtime() < deadline) SystemClock.sleep(10);
            if ("1".equals(System.getenv("YAJARVIS_PLAYBACK_CHECK"))) System.err.println("playback_bytes=" + total);
        } finally {
            meterThread.interrupt();
            track.release();
        }
    }
}
