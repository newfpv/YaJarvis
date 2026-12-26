package local.yajarvis;

final class MusicEcho {
    static native long create();
    static native void filter(long handle, byte[] mic, short[] ref);
    static native void destroy(long handle);

    private static final int RATE = 16000;
    static final int FRAME_SAMPLES = RATE / 100;

    static final class Reference {
        private final short[] ring = new short[RATE * 480 / 1000];
        private final int inputRate;
        private int weight;
        private long sum, produced, consumed;
        private long playbackWrap, lastPlaybackHead;
        private boolean playing;

        Reference(int inputRate) {
            this.inputRate = inputRate;
        }

        void append(byte[] pcm, int offset, int length) {
            for (int end = offset + length; offset < end; offset += 4) {
                int left = (short) ((pcm[offset] & 255) | pcm[offset + 1] << 8);
                int right = (short) ((pcm[offset + 2] & 255) | pcm[offset + 3] << 8);
                int mono = (left + right) / 2;
                // Average each output sample's interval, including fractional input samples.
                int remaining = RATE;
                while (remaining > 0) {
                    int take = Math.min(inputRate - weight, remaining);
                    sum += (long) mono * take;
                    weight += take;
                    remaining -= take;
                    if (weight == inputRate) {
                        ring[(int) (produced % ring.length)] = (short) (sum / inputRate);
                        produced++;
                        weight = 0;
                        sum = 0;
                    }
                }
            }

            long oldest = produced - ring.length;
            if (consumed < oldest) {
                consumed = (oldest + FRAME_SAMPLES - 1) / FRAME_SAMPLES * FRAME_SAMPLES;
            }
        }

        void play() {
            playing = true;
        }

        boolean take(long playedInputFrames, short[] output) {
            if (!playing)
                return false;
            if (playedInputFrames < lastPlaybackHead)
                playbackWrap += 1L << 32;
            lastPlaybackHead = playedInputFrames;
            long played = (playbackWrap + playedInputFrames) * RATE / inputRate;
            if (Math.min(played, produced) - consumed < FRAME_SAMPLES)
                return false;
            for (int i = 0; i < FRAME_SAMPLES; i++) {
                output[i] = ring[(int) ((consumed + i) % ring.length)];
            }
            consumed += FRAME_SAMPLES;
            return true;
        }
    }

    // The microphone thread owns the DSP handle. Replacing a reference also replaces
    // the filter history, so a seek cannot feed the new stream into the old model.
    static final class Capture implements AutoCloseable {
        private Reference stream;
        private long handle;
        private boolean unavailable;

        void process(Reference current, byte[] mic, short[] reference) {
            if (unavailable)
                return;
            try {
                if (stream != current) {
                    close();
                    stream = current;
                }
                if (handle == 0 && reference != null) {
                    System.loadLibrary("musicecho");
                    handle = create();
                }
                if (handle != 0)
                    filter(handle, mic, reference);
            } catch (LinkageError failure) {
                unavailable = true;
                android.util.Log.w("YaAudio", "Music echo cancellation unavailable", failure);
            }
        }

        @Override
        public void close() {
            if (handle != 0) {
                destroy(handle);
                handle = 0;
            }
            stream = null;
        }
    }
}
