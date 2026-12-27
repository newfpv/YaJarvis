package local.yajarvis;
import java.util.Arrays;
import java.io.ByteArrayOutputStream;

public class Stereo48Test {
    static byte[] stream(int block, double hz) {
        Stereo48 filter = new Stereo48();
        ByteArrayOutputStream result = new ByteArrayOutputStream();
        byte[] in = new byte[block * 4], out = new byte[Stereo48.capacity(in.length)];
        for (int i = 0; i < 44100;) {
            int n = Math.min(44100 - i, block);
            for (int j = 0; j < n; j++, i++) {
                int v = (int) Math.round(24000 * Math.sin(i * hz * 2 * Math.PI / 44100));
                in[4 * j] = (byte) v;
                in[4 * j + 1] = (byte) (v >> 8);
            }
            result.write(out, 0, filter.convert(in, 4 * n, out));
        }
        return result.toByteArray();
    }
    public static void main(String[] args) {
        for (double hz : new double[] {997, 10000, 18000}) {
            byte[] pcm = stream(1024, hz);
            if (pcm.length != 48000 * 4 || !Arrays.equals(pcm, stream(1, hz))
                || !Arrays.equals(pcm, stream(701, hz)))
                throw new AssertionError("packet drift");
            double max = 0;
            for (int i = 240; i < 48000; i++) {
                double expected = 24000 * Math.sin((i / 48000.0 - 32.0 / 44100) * 2 * Math.PI * hz);
                int actual = (pcm[i * 4] & 255) | (pcm[i * 4 + 1] << 8);
                max = Math.max(max, Math.abs(expected - actual));
                if (pcm[i * 4 + 2] != 0 || pcm[i * 4 + 3] != 0)
                    throw new AssertionError("crosstalk");
            }
            if (max > 12)
                throw new AssertionError("max error " + max);
            System.out.println(hz + " Hz: 48000 frames, max error=" + max);
        }
    }
}
