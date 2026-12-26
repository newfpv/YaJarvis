package local.yajarvis;

import android.content.Context;
import android.media.AudioManager;
import android.net.LocalServerSocket;
import android.net.LocalSocket;
import android.net.LocalSocketAddress;
import android.util.Log;
import java.io.*;
import static android.media.AudioManager.STREAM_MUSIC;

final class MediaVolume implements Closeable {
    private final Context app;
    private final LocalSocket listener = new LocalSocket();
    private volatile boolean closed;

    static int getPercent(Context c) {
        AudioManager a = c.getSystemService(AudioManager.class);
        return Math.round(
            100f * a.getStreamVolume(STREAM_MUSIC) / Math.max(1, a.getStreamMaxVolume(STREAM_MUSIC)));
    }

    static void setPercent(Context c, int percent) {
        if (percent < 0 || percent > 100)
            return;
        AudioManager a = c.getSystemService(AudioManager.class);
        int target = Math.round(percent * a.getStreamMaxVolume(STREAM_MUSIC) / 100f);
        try {
            if (a.getStreamVolume(STREAM_MUSIC) != target)
                a.setStreamVolume(STREAM_MUSIC, target, 0);
        } catch (SecurityException denied) {
            Log.w("YaVolume", "Android blocked volume change");
        }
    }

    MediaVolume(Context context) throws IOException {
        app = context.getApplicationContext();
        File path = new File(app.getFilesDir(), "volume.sock");
        path.delete();
        try {
            listener.bind(new LocalSocketAddress(path.toString(), LocalSocketAddress.Namespace.FILESYSTEM));
            LocalServerSocket server = new LocalServerSocket(listener.getFileDescriptor());
            new Thread(() -> serve(server), "YaVolume").start();
        } catch (IOException e) {
            close();
            throw e;
        }
    }

    private void serve(LocalServerSocket server) {
        AudioManager a = app.getSystemService(AudioManager.class);
        while (!closed) {
            LocalSocket client;
            try {
                client = server.accept();
            } catch (IOException e) {
                return;
            }
            try (LocalSocket socket = client) {
                if (socket.getPeerCredentials().getUid() != android.os.Process.myUid())
                    continue;
                socket.setSoTimeout(500);
                int op = socket.getInputStream().read();
                if (closed || op < 0 || op > 105)
                    continue;
                if (op <= 100)
                    setPercent(app, op);
                else if (op != 105) {
                    int direction = op == 101 ? AudioManager.ADJUST_RAISE
                        : op == 102           ? AudioManager.ADJUST_LOWER
                        : op == 103           ? AudioManager.ADJUST_MUTE
                                              : AudioManager.ADJUST_UNMUTE;
                    a.adjustStreamVolume(STREAM_MUSIC, direction, 0);
                }
                socket.getOutputStream().write(getPercent(app));
            } catch (IOException | SecurityException ignored) {
            }
        }
    }

    @Override
    public void close() {
        closed = true;
        try {
            listener.close();
        } catch (IOException ignored) {
        }
    }
}
