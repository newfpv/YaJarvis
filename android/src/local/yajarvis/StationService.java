package local.yajarvis;

import android.app.*;
import android.content.*;
import android.os.*;
import android.system.Os;
import java.io.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import java.util.*;
import java.util.concurrent.*;
import org.json.JSONObject;

public final class StationService extends Service {
    static volatile boolean running, ready;
    static volatile String status = "", base = "", panelUrl = "", webview = "";
    private final Handler ui = new Handler(Looper.getMainLooper());
    private final ScheduledExecutorService worker = Executors.newSingleThreadScheduledExecutor();
    private volatile boolean closed;
    private java.lang.Process core;
    private StationAudio audio;
    private MediaVolume volume;
    private android.media.AudioManager media;
    private long mediaSince;
    private Wake wake;
    private Overlay overlay;
    private long showUntil;
    private int failures;
    private Overlay.State previous;
    private String previousDetail = "";
    private long nextOverlayRefresh;
    private long activationErrorUntil;

    @Override
    public IBinder onBind(Intent i) {
        return null;
    }
    @Override
    public void onCreate() {
        super.onCreate();
        media = getSystemService(android.media.AudioManager.class);
        overlay = new Overlay(this, this::onButton);
        NotificationManager nm = getSystemService(NotificationManager.class);
        nm.createNotificationChannel(
            new NotificationChannel("voice", "Ассистент", NotificationManager.IMPORTANCE_LOW));
        PendingIntent open = PendingIntent.getActivity(
            this, 0, new Intent(this, MainActivity.class), PendingIntent.FLAG_IMMUTABLE);
        PendingIntent stop = PendingIntent.getService(
            this, 1, new Intent(this, StationService.class).setAction("stop"), PendingIntent.FLAG_IMMUTABLE);
        startForeground(1,
            new Notification.Builder(this, "voice")
                .setSmallIcon(android.R.drawable.ic_btn_speak_now)
                .setContentTitle("YaJarvis · микрофон включён")
                .setContentText("Ожидание слова «Джарвис»")
                .setOngoing(true)
                .setContentIntent(open)
                .addAction(new Notification.Action.Builder(null, "Остановить", stop).build())
                .build());
        running = true;
        status = "Запуск ядра…";
        worker.execute(this::boot);
    }
    @Override
    public int onStartCommand(Intent intent, int flags, int id) {
        if (intent != null && "stop".equals(intent.getAction()))
            stopSelf();
        if (intent != null && "talk".equals(intent.getAction()) && ready)
            worker.execute(() -> activate(true));
        return START_NOT_STICKY;
    }
    private JSONObject control(int command) throws Exception {
        return control(command, null);
    }

    private JSONObject control(int command, String phrase) throws Exception {
        try (android.net.LocalSocket socket = new android.net.LocalSocket()) {
            socket.connect(
                new android.net.LocalSocketAddress(new File(getFilesDir(), "control.sock").getPath(),
                    android.net.LocalSocketAddress.Namespace.FILESYSTEM));
            socket.setSoTimeout(3000);
            DataOutputStream out = new DataOutputStream(socket.getOutputStream());
            out.writeByte(command);
            if (command == 3 || command == 5) {
                byte[] text = phrase.getBytes(StandardCharsets.UTF_8);
                out.writeShort(text.length);
                out.write(text);
            }
            BufferedReader reader =
                new BufferedReader(new InputStreamReader(socket.getInputStream(), StandardCharsets.UTF_8));
            return new JSONObject(reader.readLine());
        }
    }
    private void boot() {
        String step = "подготовка";
        try {
            File dir = getFilesDir();
            volume = new MediaVolume(this);
            String libs = getApplicationInfo().nativeLibraryDir;
            File link = new File(dir, "aplay");
            if (!link.exists() || !link.getCanonicalPath().equals(libs + "/libaplay.so")) {
                link.delete();
                Os.symlink(libs + "/libaplay.so", link.toString());
            }
            for (String file : new String[] {"oww.bin", "wake.bin", "wake_oww.bin"}) {
                try (InputStream in = getAssets().open(file);
                     FileOutputStream out = new FileOutputStream(new File(dir, file))) {
                    byte[] buf = new byte[8192];
                    int n;
                    while ((n = in.read(buf)) > 0) out.write(buf, 0, n);
                }
            }
            String addr;
            try (ServerSocket s = new ServerSocket(0, 1, InetAddress.getByName("127.0.0.1"))) {
                addr = "127.0.0.1:" + s.getLocalPort();
            }
            base = "http://" + addr;
            step = "ядро";
            ProcessBuilder pb = new ProcessBuilder(libs + "/libjarvis.so", "-listen", addr, "-data",
                dir.toString(), "-mic", new File(dir, "mic.sock").toString());
            pb.directory(dir);
            pb.environment().put("PATH", dir + ":/system/bin");
            pb.environment().put("YJ_DIR", dir.toString());
            pb.environment().put("TZ", TimeZone.getDefault().getID());
            pb.redirectError(new File("/dev/null")).redirectOutput(new File("/dev/null"));
            core = pb.start();
            core.getOutputStream().close();
            step = "запуск сервера";
            for (int i = 0; i < 80; i++) {
                if (!core.isAlive())
                    throw new IOException("exit " + core.exitValue());
                try {
                    control(0);
                    break;
                } catch (IOException ignored) {
                }
                Thread.sleep(125);
            }
            if (!core.isAlive() || closed)
                return;
            webview = control(2).getString("webview");
            step = "микрофон";
            audio = new StationAudio(
                dir, msg -> android.util.Log.w("YaStation", "Audio error: " + msg.split(":")[0]));
            wake = new Wake(this,
                ()
                    -> {
                    if (!closed)
                        worker.execute(() -> activate(false));
                },
                phrase -> {
                    if (!closed)
                        worker.execute(() -> {
                            if (closed || !ready || !wake.enabled)
                                return;
                            try {
                                displayIndicators(control(3, phrase), false);
                            } catch (Exception ignored) {
                                status = "Не удалось выполнить локальную команду";
                            }
                        });
                });
            audio.onPcm = wake::accept;
            audio.start();
            wake.start();
            ready = true;
            getSystemService(NotificationManager.class).cancel(BootReceiver.NOTICE);
            worker.scheduleWithFixedDelay(this::poll, 0, 300, TimeUnit.MILLISECONDS);
        } catch (Exception ex) {
            if (!closed)
                fail(step, ex);
        } finally {
            if (closed)
                clean();
        }
    }
    private void fail(String step, Exception ex) {
        status = "Ошибка · " + step + " (" + ex.getClass().getSimpleName() + ")";
        android.util.Log.e("YaStation", status + (ex instanceof IOException ? " " + ex.getMessage() : ""));
        ui.post(this::stopSelf);
    }
    private void activate(boolean manual) {
        try {
            if (closed || !ready)
                return;
            JSONObject s = control(0);
            if (s.optBoolean("talking") || (!manual && !s.optBoolean("wake")))
                return;
            showUntil = SystemClock.elapsedRealtime() + 1600;
            activationErrorUntil = 0;
            displayIndicators(s, false);
            control(1);
        } catch (Exception e) {
            status = "Не удалось начать разговор";
            showUntil = 0;
            activationErrorUntil = SystemClock.elapsedRealtime() + 2300;
        }
    }

    private String lastTimer = "";
    private boolean lastExternal;
    private String selectedTimer = "", visibleTimer = "";
    private boolean external, visibleExternal;
    private long externalPausedUntil;

    private void onButton(String action) {
        if (closed || !ready)
            return;
        String id = visibleTimer;
        boolean externalPlayer = visibleExternal;
        worker.execute(() -> {
            if (closed || !ready)
                return;
            try {
                if ("timerStop".equals(action)) {
                    if (!id.isEmpty())
                        control(5, "timerStop:" + id);
                } else if ("voiceStop".equals(action)) {
                    showUntil = activationErrorUntil = 0;
                    control(5, action);
                } else if (externalPlayer) {
                    int key;
                    switch (action) {
                        case "pause":
                            key = 127;
                            externalPausedUntil = SystemClock.elapsedRealtime() + 30000;
                            break;
                        case "resume":
                            key = 126;
                            externalPausedUntil = 0;
                            break;
                        case "stop":
                            key = 86;
                            externalPausedUntil = 0;
                            break;
                        case "next":
                            key = 87;
                            break;
                        case "prev":
                            key = 88;
                            break;
                        default:
                            return;
                    }
                    media.dispatchMediaKeyEvent(
                        new android.view.KeyEvent(android.view.KeyEvent.ACTION_DOWN, key));
                    media.dispatchMediaKeyEvent(
                        new android.view.KeyEvent(android.view.KeyEvent.ACTION_UP, key));
                } else {
                    control(5, action);
                }
                poll();
            } catch (Exception failure) {
                activationErrorUntil = SystemClock.elapsedRealtime() + 1800;
            }
        });
    }

    private void display(Overlay.State state, String detail) {
        String id = selectedTimer;
        boolean systemPlayer = external;
        long now = SystemClock.elapsedRealtime();
        if (previous == state && previousDetail.equals(detail) && id.equals(lastTimer)
            && systemPlayer == lastExternal
            && (state == null || now < nextOverlayRefresh))
            return;
        lastTimer = id;
        lastExternal = systemPlayer;
        previous = state;
        previousDetail = detail;
        nextOverlayRefresh = now + 2000;
        ui.post(() -> {
            visibleTimer = id;
            visibleExternal = systemPlayer;
            if (!closed)
                overlay.show(state, detail);
        });
    }

    private void displayIndicators(JSONObject snapshot, boolean busy) {
        String ringing = snapshot.isNull("ringing") ? "" : snapshot.optString("ringing");
        JSONObject timer = snapshot.optJSONObject("timer");
        JSONObject music = snapshot.optJSONObject("music");
        selectedTimer = !snapshot.isNull("ringing_id") ? snapshot.optString("ringing_id")
            : timer == null                            ? ""
                                                       : timer.optString("id");
        external = false;
        String phase = snapshot.optString("phase");
        String led = snapshot.optString("led");
        long now = SystemClock.elapsedRealtime();


        // Android reports media activity without exposing notification contents.
        // Ignore our own voice output and short UI sounds.
        if (media == null || audio == null || audio.hasLocalOutput() || !media.isMusicActive()) {
            mediaSince = 0;
        } else if (mediaSince == 0) {
            mediaSince = now;
        }

        if ("timer".equals(ringing) || (timer != null && timer.optBoolean("ringing"))) {
            display(Overlay.State.TIMER_RINGING, "");
        } else if ("reminder".equals(ringing)) {
            display(Overlay.State.REMINDER, "");
        } else if ("alarm".equals(ringing) || "alarm".equals(phase) || "alarm".equals(led)) {
            display(Overlay.State.ALARM, "");
        } else if (now < activationErrorUntil) {
            display(Overlay.State.ERROR, "Запуск разговора");
        } else if ("error".equals(led) || "error".equals(phase)) {
            display(Overlay.State.ERROR, "");
        } else if ("listening".equals(phase)) {
            display(Overlay.State.LISTENING, "");
        } else if ("thinking".equals(phase)) {
            display(Overlay.State.THINKING, "");
        } else if ("speaking".equals(phase)) {
            display(Overlay.State.SPEAKING, "");
        } else if (busy || now < showUntil) {
            display(Overlay.State.CONNECTING, "");
        } else if ("bluetooth".equals(led) || "bluetooth".equals(phase)) {
            display(Overlay.State.BLUETOOTH, "");
        } else if (timer != null) {
            display(timer.optBoolean("paused") ? Overlay.State.TIMER_PAUSED : Overlay.State.TIMER,
                formatCountdown(timer.optLong("seconds")));
        } else if (music != null && music.optBoolean("playing")) {
            display(music.optBoolean("buffering") ? Overlay.State.MUSIC_LOADING : Overlay.State.MUSIC,
                trackTitle(music));
        } else if (mediaSince != 0 && now - mediaSince >= 1000) {
            external = true;
            display(Overlay.State.MUSIC, "");
        } else if (music != null && music.optBoolean("paused")) {
            display(Overlay.State.MUSIC_PAUSED, trackTitle(music));
        } else if (externalPausedUntil > now) {
            external = true;
            display(Overlay.State.MUSIC_PAUSED, "");
        } else if (snapshot.optBoolean("muted")) {
            display(Overlay.State.MUTED, "");
        } else {
            display(null, "");
        }
    }

    private static String formatCountdown(long seconds) {
        long remaining = Math.max(0, seconds);
        if (remaining >= 3600) {
            return String.format(
                Locale.ROOT, "%d:%02d:%02d", remaining / 3600, remaining / 60 % 60, remaining % 60);
        }
        return String.format(Locale.ROOT, "%02d:%02d", remaining / 60, remaining % 60);
    }

    private static String trackTitle(JSONObject music) {
        return music.isNull("title") ? "" : music.optString("title").trim();
    }
    private void poll() {
        try {
            JSONObject s = control(0);
            wake.commands = s.optBoolean("commands");
            panelUrl = s.isNull("panel") ? "" : s.optString("panel");
            failures = 0;
            boolean busy = s.getBoolean("talking");
            wake.enabled = !busy && s.optBoolean("wake");
            if (busy)
                showUntil = 0;
            displayIndicators(s, busy);
            status = s.optBoolean("needsLogin")
                ? "Для GPT-Live войдите в ChatGPT в разделе «Голос и ИИ». Микрофон включён."
                : busy                 ? "Идёт разговор"
                : !s.optBoolean("mic") ? "Нет сигнала микрофона"
                : !wake.enabled        ? "Активация отключена"
                : wake.loaded          ? "Слушаю «Джарвис» · Vosk"
                                       : "Слушаю «Джарвис»";
        } catch (Exception e) {
            if (++failures >= 5 && !closed)
                fail("связь с ядром", e);
        }
    }
    private void clean() {
        if (wake != null)
            wake.interrupt();
        if (audio != null)
            audio.close();
        if (core != null)
            core.destroyForcibly();
        if (volume != null)
            volume.close();
    }
    @Override
    public void onDestroy() {
        closed = true;
        ready = running = false;
        panelUrl = webview = "";
        overlay.close();
        worker.shutdownNow();
        clean();
        super.onDestroy();
    }
}
