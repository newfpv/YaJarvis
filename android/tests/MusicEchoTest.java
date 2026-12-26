package local.yajarvis;

final class MusicEchoTest {
    public static void main(String[] args) {
        short[] frame = new short[MusicEcho.FRAME_SAMPLES];
        MusicEcho.Reference reference = new MusicEcho.Reference(48000);
        byte[] pcm = new byte[960 * 4];
        for (int i = 0; i < 960; i++) {
            write(pcm, i * 4, i < 480 ? 900 : -900);
            write(pcm, i * 4 + 2, i < 480 ? 300 : -300);
        }
        reference.append(pcm, 0, 479 * 4);
        require(!reference.take(480, frame), "prebuffer must not publish");
        reference.play();
        require(!reference.take(479, frame), "short write must not publish an incomplete frame");
        reference.append(pcm, 479 * 4, pcm.length - 479 * 4);
        require(!reference.take(479, frame), "unplayed samples must not publish");
        require(reference.take(480, frame), "first frame");
        for (short sample : frame) require(sample == 600, "stereo downmix");
        require(!reference.take(480, frame), "first frame may only be consumed once");
        require(reference.take(960, frame), "second frame");
        for (short sample : frame) require(sample == -600, "signed samples");
        require(!new MusicEcho.Reference(48000).take(960, frame), "replacement starts empty");

        reference = new MusicEcho.Reference(44100);
        byte[] music = new byte[441 * 4];
        reference.append(music, 0, music.length);
        reference.play();
        require(!reference.take(440, frame), "44.1 kHz head just below one frame");
        require(reference.take(441, frame), "44.1 kHz produces a whole frame in 10 ms");

        reference = new MusicEcho.Reference(16000);
        byte[] mono = new byte[160 * 4];
        reference.play();
        for (int i = 1; i <= 49; i++) {
            for (int j = 0; j < mono.length; j += 4) {
                write(mono, j, i);
                write(mono, j + 2, i);
            }
            reference.append(mono, 0, mono.length);
        }
        require(reference.take(49 * 160, frame), "bounded queue can still produce a frame");
        require(frame[0] == 2, "bounded queue drops one oldest frame");

        require(Wake.addressed("эй джарвис"), "prefix wake word");
        require(Wake.addressed("слова из песни Джарвис, тише"), "wake word after music");
        require(Wake.addressed("слова джар вис"), "split wake word");
        require(!Wake.addressed("слова джарвису jarvis2"), "word boundaries");
        for (String phrase : new String[] {"громче", "тише", "сделай громче", "сделай тише"}) {
            require(Wake.accepts(phrase, true), "offline volume phrase");
            require(!Wake.accepts(phrase, false), "disabled offline volume phrase");
        }
    }

    private static void write(byte[] pcm, int offset, int sample) {
        pcm[offset] = (byte) sample;
        pcm[offset + 1] = (byte) (sample >> 8);
    }

    private static void require(boolean condition, String reason) {
        if (!condition)
            throw new AssertionError(reason);
    }
}
