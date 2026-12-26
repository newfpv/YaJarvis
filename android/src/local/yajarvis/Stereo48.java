package local.yajarvis;

// 44.1 kHz stereo PCM16 to the 48 kHz hardware mixer. Preserve the fractional
// position and filter history across all socket writes, including short ones.
final class Stereo48 {
    private static final int PHASES = 160, STEP = 147, TAPS = 64;
    private static final float[][] filters = filters();
    private final short[] ring = new short[TAPS * 4];
    private int head, phase;
    private int fade;

    private static float[][] filters() {
        float[][] bank = new float[PHASES][TAPS];
        for (int p = 0; p < PHASES; ++p) {
            double total = 0;
            for (int k = 0; k < TAPS; ++k) {
                double x = k - TAPS / 2 + p / (double) PHASES;
                double a = Math.PI * x;
                double window = 0.42 + 0.5 * Math.cos(a / 32) + 0.08 * Math.cos(a / 16);
                double weight = (x == 0 ? 0.96 : Math.sin(0.96 * a) / a) * window;
                bank[p][k] = (float) weight;
                total += weight;
            }
            for (int k = 0; k < TAPS; ++k) bank[p][k] /= total;
        }
        return bank;
    }

    static int capacity(int bytes) {
        return ((bytes / 4 * PHASES + STEP - 1) / STEP) * 4;
    }

    private static void write(byte[] dst, int pos, float v) {
        int value = Math.max(-32768, Math.min(32767, Math.round(v)));
        dst[pos] = (byte) value;
        dst[pos + 1] = (byte) (value >> 8);
    }

    int convert(byte[] src, int length, byte[] dst) {
        int out = 0;
        for (int i = 0; i < length; i += 4) {
            head = (head - 2) & (2 * TAPS - 1);
            ring[head] = ring[head + 2 * TAPS] = (short) ((src[i] & 255) | src[i + 1] << 8);
            ring[head + 1] = ring[head + 2 * TAPS + 1] = (short) ((src[i + 2] & 255) | src[i + 3] << 8);
            while (phase < PHASES) {
                float[] filter = filters[phase];
                float l = 0, r = 0;
                for (int k = 0, j = head; k < TAPS; k++, j += 2) {
                    l += filter[k] * ring[j];
                    r += filter[k] * ring[j + 1];
                }
                // Smooth a new stream starting at a nonzero sample after a seek.
                if (fade < 240) {
                    float gain = ++fade / 240f;
                    l *= gain;
                    r *= gain;
                }
                write(dst, out, l);
                write(dst, out + 2, r);
                out += 4;
                phase += STEP;
            }
            phase -= PHASES;
        }
        return out;
    }
}
