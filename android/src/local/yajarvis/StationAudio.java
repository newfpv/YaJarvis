package local.yajarvis;

import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioRecord;
import android.media.audiofx.AcousticEchoCanceler;
import android.media.AudioTrack;
import android.media.MediaRecorder;
import android.net.LocalServerSocket;
import android.net.LocalSocket;
import android.net.LocalSocketAddress;
import android.os.Build;
import android.os.Process;
import android.os.SystemClock;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;
import android.system.StructPollfd;

import java.io.DataInputStream;
import java.io.File;
import java.io.IOException;
import java.util.Arrays;
import java.util.HashMap;
import java.util.Map;
import java.util.function.Consumer;

final class StationAudio implements AutoCloseable {
    private static final int MIC_RATE = 16000;
    private static final int MIC_FRAME_BYTES = MIC_RATE / 100 * 2;
    private static final int OUTPUT_MAGIC = 0x594a5031; // YJP1
    private static final int MAX_CHUNK = 4096;
    private static final int VOICE_PREBUFFER_MS = 220;

    private final File outputPath;
    private final LocalSocketAddress microphoneAddress;
    private final Consumer<String> error;
    public volatile Consumer<byte[]> onPcm;
    private volatile boolean running;
    private LocalSocket listener;
    private static final int MAX_OUTPUTS = 6;
    private final Map<LocalSocket, Thread> outputs = new HashMap<>();
    private long outputInode;
    private Thread captureThread;
    private Thread playbackThread;

    StationAudio(File dir, Consumer<String> error) {
        this.error = error;
        outputPath = new File(dir, "out.sock");
        microphoneAddress = address(new File(dir, "mic.sock"));
    }

    private static LocalSocketAddress address(File file) {
        return new LocalSocketAddress(file.getAbsolutePath(), LocalSocketAddress.Namespace.FILESYSTEM);
    }

    synchronized void start() throws Exception {
        if (running)
            return;

        int minimum = AudioRecord.getMinBufferSize(
            MIC_RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
        if (minimum <= 0)
            throw new IOException("16 kHz microphone is unavailable");

        LocalSocket socket = new LocalSocket();
        Microphone mic = openMicrophone(Math.max(minimum, MIC_FRAME_BYTES * 8));
        try {
            removeStaleOutput();
            socket.bind(address(outputPath));
            outputInode = Os.lstat(outputPath.getAbsolutePath()).st_ino;
            LocalServerSocket server = new LocalServerSocket(socket.getFileDescriptor());
            listener = socket;
            running = true;
            playbackThread = new Thread(() -> playback(server), "YaJarvis output");
            captureThread = new Thread(() -> capture(mic), "YaJarvis microphone");
            playbackThread.start();
            captureThread.start();
        } catch (Exception failure) {
            running = false;
            mic.close();
            closeSocket(socket);
            removeOwnedOutput();
            listener = null;
            throw failure;
        }
    }

    private void removeStaleOutput() throws IOException, ErrnoException {
        String path = outputPath.getAbsolutePath();
        try {
            if (!OsConstants.S_ISSOCK(Os.lstat(path).st_mode))
                throw new IOException("Output socket path is occupied");
            Os.remove(path);
        } catch (ErrnoException e) {
            if (e.errno != OsConstants.ENOENT)
                throw e;
        }
    }

    private void removeOwnedOutput() {
        String path = outputPath.getAbsolutePath();
        try {
            if (outputInode != 0 && Os.lstat(path).st_ino == outputInode)
                Os.remove(path);
        } catch (ErrnoException ignored) {
        } finally {
            outputInode = 0;
        }
    }

    private static final class Microphone implements AutoCloseable {
        final AudioRecord record;
        AcousticEchoCanceler aec;

        Microphone(int source, int bytes) {
            record = new AudioRecord(
                source, MIC_RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT, bytes);
        }

        boolean enableEchoCancellation() {
            try {
                if (!AcousticEchoCanceler.isAvailable())
                    return false;
                aec = AcousticEchoCanceler.create(record.getAudioSessionId());
                if (aec == null)
                    return false;
                if (!aec.getEnabled())
                    aec.setEnabled(true);
                return aec.getEnabled();
            } catch (RuntimeException unsupported) {
                return false;
            }
        }

        @Override
        public void close() {
            try {
                if (aec != null)
                    aec.release();
            } finally {
                record.release();
            }
        }
    }

    private static Microphone openMicrophone(int bytes) throws IOException {
        // Request the vendor's echo reference without changing global call mode
        // or routing music to the phone earpiece.
        for (int source : new int[] {MediaRecorder.AudioSource.VOICE_COMMUNICATION,
                 MediaRecorder.AudioSource.VOICE_RECOGNITION}) {
            Microphone mic = null;
            boolean started = false;
            try {
                mic = new Microphone(source, bytes);
                if (mic.record.getState() != AudioRecord.STATE_INITIALIZED)
                    continue;
                mic.enableEchoCancellation();
                mic.record.startRecording();
                started = mic.record.getRecordingState() == AudioRecord.RECORDSTATE_RECORDING;
                if (started) {
                    return mic;
                }
            } catch (IllegalArgumentException | IllegalStateException unsupported) {
                // Some vendor HALs reject VOICE_COMMUNICATION at 16 kHz.
            } finally {
                if (!started && mic != null)
                    mic.close();
            }
        }
        throw new IOException("Could not start microphone recording");
    }

    private void capture(Microphone mic) {
        AudioRecord record = mic.record;
        LocalSocket sender = null;
        byte[] frame = new byte[MIC_FRAME_BYTES];
        int offset = 0;
        boolean reportedSocketError = false;
        try {
            while (running) {
                int count = record.read(frame, offset, frame.length - offset, AudioRecord.READ_NON_BLOCKING);
                if (count < 0)
                    throw new IOException("Microphone read failed: " + count);
                if (count == 0) {
                    Thread.sleep(5);
                    continue;
                }
                offset += count;
                if (offset < frame.length)
                    continue;
                offset = 0;
                Consumer<byte[]> callback = onPcm;
                if (callback != null) {
                    try {
                        callback.accept(frame.clone());
                    } catch (RuntimeException e) {
                        if (running)
                            error.accept("Microphone listener: " + e.getMessage());
                    }
                }

                if (sender == null) {
                    LocalSocket candidate = new LocalSocket(LocalSocket.SOCKET_DGRAM);
                    try {
                        candidate.connect(microphoneAddress);
                        int flags = Os.fcntlInt(candidate.getFileDescriptor(), OsConstants.F_GETFL, 0);
                        Os.fcntlInt(candidate.getFileDescriptor(), OsConstants.F_SETFL,
                            flags | OsConstants.O_NONBLOCK);
                        sender = candidate;
                        reportedSocketError = false;
                    } catch (IOException | ErrnoException e) {
                        closeSocket(candidate);
                        // jarvisd owns mic.sock and can start or restart after the recorder.
                        if (running && !reportedSocketError
                            && new File(microphoneAddress.getName()).exists()) {
                            error.accept("Microphone socket: " + e.getMessage());
                            reportedSocketError = true;
                        }
                        continue;
                    }
                }
                try {
                    Os.write(sender.getFileDescriptor(), frame, 0, frame.length);
                } catch (ErrnoException e) {
                    if (e.errno == OsConstants.EAGAIN || e.errno == OsConstants.EINTR)
                        continue;
                    closeSocket(sender);
                    sender = null;
                }
            }
        } catch (InterruptedException ignored) {
            Thread.currentThread().interrupt();
        } catch (IOException | RuntimeException e) {
            if (running)
                error.accept("Microphone: " + e.getMessage());
        } finally {
            closeSocket(sender);
            mic.close();
        }
    }

    private void playback(LocalServerSocket server) {
        while (running) {
            LocalSocket socket;
            try {
                socket = server.accept();
            } catch (IOException e) {
                if (running)
                    error.accept("Audio output socket: " + e.getMessage());
                return;
            }

            synchronized (this) {
                if (!running) {
                    closeSocket(socket);
                    return;
                }
                if (outputs.size() >= MAX_OUTPUTS) {
                    closeSocket(socket);
                    continue;
                }
                Thread stream = new Thread(() -> playClient(socket), "YaJarvis stream");
                outputs.put(socket, stream);
                stream.start();
            }
        }
    }

    private void playClient(LocalSocket socket) {
        try {
            Process.setThreadPriority(Process.THREAD_PRIORITY_AUDIO);
        } catch (SecurityException ignored) {
            // Some devices restrict changes to the audio scheduling priority.
        }
        try {
            play(socket);
        } catch (IOException ignored) {
            // Interrupting a voice answer closes its stream before the end marker.
        } catch (RuntimeException e) {
            if (running)
                error.accept("Audio output: " + e.getMessage());
        } finally {
            closeSocket(socket);
            synchronized (this) {
                outputs.remove(socket);
                localOutputUntil = SystemClock.elapsedRealtime() + 500;
            }
        }
    }

    private long localOutputUntil;

    synchronized boolean hasLocalOutput() {
        return !outputs.isEmpty() || SystemClock.elapsedRealtime() < localOutputUntil;
    }

    private void play(LocalSocket socket) throws IOException {
        DataInputStream input = new DataInputStream(socket.getInputStream());
        int magic = input.readInt();
        if (magic != OUTPUT_MAGIC)
            return;
        int rate = input.readInt();
        int channels = input.readInt();
        if (rate < 4000 || rate > 192000 || (channels != 1 && channels != 2))
            return;
        int mask = channels == 1 ? AudioFormat.CHANNEL_OUT_MONO : AudioFormat.CHANNEL_OUT_STEREO;
        int frameBytes = 2 * channels;
        int minimum = AudioTrack.getMinBufferSize(rate, mask, AudioFormat.ENCODING_PCM_16BIT);
        if (minimum <= 0)
            throw new IllegalStateException("PCM format unavailable at " + rate + " Hz");

        boolean voice = channels == 1;
        int bufferFrames = rate * (voice ? VOICE_PREBUFFER_MS : 50) / 1000;
        AudioTrack track = new AudioTrack.Builder()
                               .setAudioAttributes(new AudioAttributes.Builder()
                                                       .setUsage(AudioAttributes.USAGE_MEDIA)
                                                       .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                                                       .build())
                               .setAudioFormat(new AudioFormat.Builder()
                                                   .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                                                   .setSampleRate(rate)
                                                   .setChannelMask(mask)
                                                   .build())
                               .setBufferSizeInBytes(Math.max(minimum, bufferFrames * frameBytes))
                               .setTransferMode(AudioTrack.MODE_STREAM)
                               .build();
        long frames = 0;
        try {
            byte[] pcm = new byte[MAX_CHUNK];
            int startFrames = track.getBufferSizeInFrames();
            if (voice && Build.VERSION.SDK_INT >= 31) {
                startFrames = track.setStartThresholdInFrames(Math.min(startFrames, bufferFrames));
            }
            boolean started = !voice;
            if (started)
                track.play();
            while (running) {
                int length = input.readInt();
                if (length == 0) {
                    // Fill the start threshold so AudioTrack can render a short clip.
                    long padding = frames > 0 ? startFrames - frames : 0;
                    if (padding > 0) {
                        Arrays.fill(pcm, (byte) 0);
                        while (padding > 0 && running) {
                            int count = (int) Math.min(padding, pcm.length / frameBytes);
                            int bytes = count * frameBytes;
                            if (!started) {
                                int written = track.write(pcm, 0, bytes, AudioTrack.WRITE_NON_BLOCKING);
                                if (written < 0)
                                    throw new IllegalStateException("AudioTrack write failed: " + written);
                                padding -= written / frameBytes;
                                if (padding == 0 || written < bytes) {
                                    track.play();
                                    started = true;
                                }
                            } else {
                                write(track, pcm, 0, bytes);
                                padding -= count;
                            }
                        }
                    }
                    drain(track, frames, socket);
                    return;
                }
                if (length < 0 || length > pcm.length || length % frameBytes != 0)
                    return;
                input.readFully(pcm, 0, length);

                int offset = 0;
                if (!started) {
                    int prefix = (int) Math.min(length, (startFrames - frames) * frameBytes);
                    offset = track.write(pcm, 0, prefix, AudioTrack.WRITE_NON_BLOCKING);
                    if (offset < 0)
                        throw new IllegalStateException("AudioTrack write failed: " + offset);
                    if (offset < prefix || frames + offset / frameBytes >= startFrames) {
                        track.play();
                        started = true;
                    }
                }
                // A chunk can cross the start threshold. Only block after playback starts.
                if (offset < length)
                    write(track, pcm, offset, length);
                frames += length / frameBytes;
            }
        } finally {
            try {
                if (track.getState() == AudioTrack.STATE_INITIALIZED) {
                    track.pause();
                    track.flush();
                }
            } finally {
                track.release();
            }
        }
    }

    private void write(AudioTrack track, byte[] pcm, int offset, int length) {
        while (offset < length && running) {
            int written = track.write(pcm, offset, length - offset, AudioTrack.WRITE_BLOCKING);
            if (written <= 0)
                throw new IllegalStateException("AudioTrack write failed: " + written);
            offset += written;
        }
    }

    private void drain(AudioTrack track, long frames, LocalSocket socket) throws IOException {
        long deadline = SystemClock.elapsedRealtime() + 2000;
        StructPollfd peer = new StructPollfd();
        peer.fd = socket.getFileDescriptor();
        peer.events = (short) OsConstants.POLLIN;
        StructPollfd[] descriptors = {peer};
        while (running && SystemClock.elapsedRealtime() < deadline) {
            long remaining =
                (frames - Integer.toUnsignedLong(track.getPlaybackHeadPosition())) & 0xFFFF_FFFFL;
            if (remaining == 0 || remaining >= 0x8000_0000L) {
                socket.getOutputStream().write(0);
                return;
            }
            try {
                // The sender writes nothing while waiting for acknowledgement.
                if (Os.poll(descriptors, 25) > 0)
                    return;
            } catch (ErrnoException e) {
                if (e.errno != OsConstants.EINTR)
                    throw e.rethrowAsIOException();
            }
        }
        if (running)
            error.accept("Audio output did not drain before timeout");
    }

    @Override
    public void close() {
        Thread capture;
        Thread playback;
        Thread[] streams;
        synchronized (this) {
            running = false;
            if (listener != null) {
                // Wake accept before closing its descriptor on the controlling thread.
                try {
                    Os.shutdown(listener.getFileDescriptor(), OsConstants.SHUT_RDWR);
                } catch (ErrnoException ignored) {
                }
            }
            streams = outputs.values().toArray(new Thread[0]);
            for (LocalSocket client : outputs.keySet()) {
                try {
                    client.shutdownInput();
                    client.shutdownOutput();
                } catch (IOException ignored) {
                }
                closeSocket(client);
            }
            closeSocket(listener);
            listener = null;
            removeOwnedOutput();
            capture = captureThread;
            playback = playbackThread;
            captureThread = null;
            playbackThread = null;
        }
        if (capture != null)
            capture.interrupt();
        join(capture);
        join(playback);
        for (Thread stream : streams) join(stream);
    }

    private static void join(Thread thread) {
        if (thread == null || thread == Thread.currentThread())
            return;
        try {
            thread.join(500);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }

    private static void closeSocket(LocalSocket socket) {
        if (socket == null)
            return;
        try {
            socket.close();
        } catch (IOException ignored) {
        }
    }
}
