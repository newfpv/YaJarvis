import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioTrack;
import android.os.SystemClock;
import java.io.BufferedInputStream;

public final class PcmPlayback {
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
        try {
            if (track.getState() != AudioTrack.STATE_INITIALIZED) throw new IllegalStateException("Playback init failed");
            track.play();
            BufferedInputStream input = new BufferedInputStream(System.in);
            byte[] data = new byte[4096];
            long total = 0;
            int count;
            while ((count = input.read(data)) != -1) {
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
            track.release();
        }
    }
}