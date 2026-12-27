package local.yajarvis;

import android.content.Context;
import android.os.SystemClock;
import java.io.*;
import java.util.concurrent.*;
import java.util.zip.*;
import java.util.function.Consumer;
import java.util.regex.Pattern;
import org.json.JSONObject;

final class Wake extends Thread {
    private static final Pattern NAME =
        Pattern.compile("(?iu)(?<![\\p{L}\\p{N}])(джарвис|джарфис|джар вис|jarvis)(?![\\p{L}\\p{N}])");

    static boolean addressed(String phrase) {
        return NAME.matcher(phrase).find();
    }

    static native long open(String path);
    static native String feed(long handle, byte[] pcm);
    static native void release(long handle);
    private final Context app;
    private final Runnable trigger;
    private final Consumer<String> offline;
    volatile boolean commands;
    // Do not act on partial recognition ("таймер на пять ... секунд")
    // or forward general conversation to the service.
    static boolean accepts(String phrase, boolean commands) {
        if (!commands)
            return false;
        switch (phrase) {
            case "стоп":
            case "хватит":
            case "пауза":
            case "продолжи":
            case "продолжай":
            case "продолжи музыку":
            case "останови музыку":
            case "громче":
            case "тише":
            case "сделай громче":
            case "сделай тише":
            case "следующий трек":
            case "предыдущий трек":
            case "выключи будильник":
            case "выключи таймер":
            case "отмени таймер":
            case "останови таймер":
            case "поставь таймер на паузу":
            case "приостанови таймер":
            case "продолжи таймер":
            case "возобнови таймер":
                return true;
            default:
                return phrase.length() <= 90
                    && phrase.matches("^(поставь |запусти |заведи )?таймер (на )?[а-яё0-9 "
                                      + "]+(секунд[уы]?|минут[уы]?|час(а|ов)?)$");
        }
    }
    private final ArrayBlockingQueue<byte[]> queue = new ArrayBlockingQueue<>(100);
    volatile boolean enabled, loaded;
    Wake(Context app, Runnable trigger, Consumer<String> offline) {
        super("Local wake word");
        this.app = app;
        this.trigger = trigger;
        this.offline = offline;
    }
    void accept(byte[] bytes) {
        if (enabled && loaded)
            queue.offer(bytes);
    }
    private File extract() throws Exception {
        File root = app.getFilesDir();
        File dir = new File(root, "vosk-model-small-ru-0.22");
        File marker = new File(dir, ".complete");
        if (!marker.exists()) {
            try (ZipInputStream zip =
                     new ZipInputStream(new BufferedInputStream(app.getAssets().open("model.zip")))) {
                ZipEntry entry;
                byte[] buf = new byte[32768];
                while ((entry = zip.getNextEntry()) != null) {
                    if (entry.isDirectory())
                        continue;
                    File dst = new File(root, entry.getName());
                    if (!dst.getCanonicalPath().startsWith(dir.getCanonicalPath() + "/"))
                        throw new IOException();
                    dst.getParentFile().mkdirs();
                    try (FileOutputStream os = new FileOutputStream(dst)) {
                        int n;
                        while ((n = zip.read(buf)) > 0) os.write(buf, 0, n);
                    }
                }
            }
            marker.createNewFile();
        }
        return dir;
    }
    @Override
    public void run() {
        long handle = 0;
        try {
            System.loadLibrary("wake");
            handle = open(extract().getAbsolutePath());
            if (handle == 0)
                throw new IOException();
            loaded = true;
            long last = 0, next = 0;
            byte[] buf = new byte[3200];
            int pos = 0;
            while (!isInterrupted()) {
                byte[] chunk = queue.take();
                long now = SystemClock.elapsedRealtime();
                if (!enabled || now < next) {
                    pos = 0;
                    continue;
                }
                if (now - last > 800) {
                    feed(handle, null);
                    pos = 0;
                }
                last = now;
                System.arraycopy(chunk, 0, buf, pos, chunk.length);
                pos += chunk.length;
                if (pos < buf.length)
                    continue;
                pos = 0;
                JSONObject result = new JSONObject(feed(handle, buf));
                String phrase = result.optString("partial", result.optString("text"));
                if (addressed(phrase)) {
                    trigger.run();
                    next = now + 3000;
                    feed(handle, null);
                } else if (result.has("text") && accepts(phrase, commands)) {
                    offline.accept(phrase);
                    feed(handle, null);
                }
            }
        } catch (InterruptedException stopped) {
            interrupt();
        } catch (Exception | LinkageError e) {
            android.util.Log.w("YaStation", "Wake unavailable: " + e.getClass().getSimpleName());
        } finally {
            loaded = false;
            if (handle != 0)
                release(handle);
        }
    }
}
