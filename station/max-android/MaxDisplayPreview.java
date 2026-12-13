import android.net.LocalSocket;
import android.net.LocalSocketAddress;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.io.DataInputStream;
import java.net.HttpURLConnection;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.StandardCopyOption;
import java.util.HashMap;
import java.util.Locale;
import java.util.Map;
import java.util.UUID;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import org.json.JSONObject;

public final class MaxDisplayPreview {
    private static final AtomicBoolean sending = new AtomicBoolean();
    private static final Map<String, ScreenImage> images = new ConcurrentHashMap<>();
    private static volatile long manualUntil;
    // The presets play for 1600 ms. Renew them early so the firmware keeps the screen.
    private static final long PRESET_RENEW_MS = 1150;
    private static final long WAKE_INTRO_MS = 450;
    private static final long NATIVE_LEASE_MS = 1750;
    private static final String FACE_SOCKET = "yajarvis-max-current-face";

    private static final class ScreenImage {
        final String path = "/screen-" + UUID.randomUUID().toString() + ".gif";
        final long expires = System.currentTimeMillis() + 30000;
        final byte[] gif;
        volatile boolean downloaded;

        ScreenImage(byte[] gif) { this.gif = gif; }
    }

    public static void main(String[] args) throws IOException {
        int port = Integer.parseInt(args[0]);
        File directory = new File(args[1]);
        String displayOrigin = "http://127.0.0.1:" + port;
        ThreadPoolExecutor requests = new ThreadPoolExecutor(2, 2, 0,
            TimeUnit.SECONDS, new ArrayBlockingQueue<>(8));
        try (ServerSocket server = new ServerSocket(port, 16, java.net.InetAddress.getByName("127.0.0.1"))) {
            Thread phases = new Thread(() -> followDialogue(directory, displayOrigin), "dialogue-display");
            phases.setDaemon(true);
            phases.start();
            while (true) {
                Socket socket = server.accept();
                if (!socket.getInetAddress().isLoopbackAddress() &&
                    !socket.getInetAddress().isSiteLocalAddress()) {
                    socket.close();
                    continue;
                }
                try {
                    requests.execute(() -> serve(socket, directory));
                } catch (java.util.concurrent.RejectedExecutionException busy) {
                    socket.close();
                }
            }
        } finally {
            requests.shutdownNow();
        }
    }

    private static void serve(Socket client, File directory) {
        try (Socket socket = client) {
            socket.setSoTimeout(2000);
            InputStream input = socket.getInputStream();
            String[] request = readLine(input).split(" ");
            OutputStream output = socket.getOutputStream();
            if (request.length != 3 || !(request[0].equals("GET") || request[0].equals("POST"))) {
                respond(output, "405 Method Not Allowed", "text/plain", new byte[0]);
                return;
            }
            Map<String, String> headers = new HashMap<>();
            for (int i = 0; i < 32; i++) {
                String line = readLine(input);
                if (line.isEmpty()) break;
                int colon = line.indexOf(':');
                if (colon < 1) throw new IOException("Malformed HTTP header");
                headers.put(line.substring(0, colon).toLowerCase(Locale.ROOT), line.substring(colon + 1).trim());
                if (i == 31) throw new IOException("Too many headers");
            }
            String name;
            String type;
            String path = request[1].split("\\?", 2)[0];
            if (request[0].equals("POST")) {
                if (path.equals("/show")) show(client, directory, headers, input, output);
                else respond(output, "404 Not Found", "text/plain", new byte[0]);
                return;
            }
            ScreenImage image = images.get(path);
            if (image != null && System.currentTimeMillis() < image.expires && isDevice(client)) {
                respond(output, "200 OK", "image/gif", image.gif);
                image.downloaded = true;
                return;
            }
            switch (path) {
                case "/": name = "index.html"; type = "text/html"; break;
                case "/display.css": name = "display.css"; type = "text/css"; break;
                case "/display.mjs": name = "display.mjs"; type = "text/javascript"; break;
                case "/gif.mjs": name = "gif.mjs"; type = "text/javascript"; break;
                case "/presets.mjs": name = "presets.mjs"; type = "text/javascript"; break;
                default:
                    respond(output, "404 Not Found", "text/plain", new byte[0]);
                    return;
            }
            respond(output, "200 OK", type, Files.readAllBytes(new File(directory, name).toPath()));
        } catch (IOException ignored) {
            // Closed or incomplete browser requests have no effect on the station.
        }
    }

    private static void show(Socket client, File directory, Map<String, String> headers,
                             InputStream input, OutputStream output) throws IOException {
        String origin = "http://" + client.getLocalAddress().getHostAddress() + ":" + client.getLocalPort();
        int size;
        try {
            size = Integer.parseInt(headers.getOrDefault("content-length", "0"));
        } catch (NumberFormatException invalid) {
            size = 0;
        }
        if (!"image/gif".equals(headers.get("content-type")) || size < 14 || size > 24576) {
            reply(output, "400 Bad Request", "Ожидается небольшой GIF 25×16.");
            return;
        }
        byte[] gif = new byte[size];
        new DataInputStream(input).readFully(gif);
        if (!origin.equals(headers.get("origin")) || !signedIn(headers.get("cookie"))) {
            reply(output, "401 Unauthorized", "Войди в панель Джарвиса и вернись сюда.");
            return;
        }
        String version = new String(gif, 0, 6, StandardCharsets.US_ASCII);
        if (!(version.equals("GIF89a") || version.equals("GIF87a"))
            || gif[6] != 25 || gif[7] != 0 || gif[8] != 16 || gif[9] != 0) {
            reply(output, "400 Bad Request", "Нужен GIF 25×16.");
            return;
        }
        if (!new File(directory, "station-auth").isFile()
                && !(new File(directory, "station-id").isFile() && new File(directory, "station-pin").isFile())) {
            reply(output, "503 Service Unavailable", "Локальное подключение к Максу пока недоступно.");
            return;
        }
        if (!sending.compareAndSet(false, true)) {
            reply(output, "409 Conflict", "Предыдущая картинка ещё отправляется.");
            return;
        }
        try {
            manualUntil = System.currentTimeMillis() + 4000;
            ScreenImage image = play(directory, "http://127.0.0.1:" + client.getLocalPort(), gif);
            if (claimNativeScreen(directory, image, 1800, 4000, true)) {
                reply(output, "200 OK", "Макс скачал GIF.");
            } else {
                reply(output, "502 Bad Gateway", "Макс не подтвердил показ.");
            }
        } catch (Exception failure) {
            reply(output, "502 Bad Gateway", "Макс не подтвердил показ.");
        } finally {
            sending.set(false);
        }
    }

    private static ScreenImage play(File directory, String origin, byte[] gif) throws Exception {
        long now = System.currentTimeMillis();
        images.values().removeIf(image -> image.expires <= now);
        ScreenImage image = new ScreenImage(gif);
        images.put(image.path, image);
        MaxLocalScreen.show(directory.getParentFile().toPath(), origin + image.path);
        return image;
    }

    private static boolean claimNativeScreen(File directory, ScreenImage image, long waitMs, long leaseMs, boolean manual)
        throws InterruptedException, IOException {
        long deadline = System.currentTimeMillis() + waitMs;
        while (!image.downloaded && System.currentTimeMillis() < deadline) Thread.sleep(30);
        if (!image.downloaded) return false;
        File lease = new File(directory, "native-display.json");
        File temporary = new File(directory, "native-display.new");
        String contents = "{\"until\":" + (System.currentTimeMillis() + leaseMs) + ",\"manual\":" + manual + "}";
        Files.write(temporary.toPath(), contents.getBytes(StandardCharsets.US_ASCII));
        Files.move(temporary.toPath(), lease.toPath(),
            StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING);
        return true;
    }

    private static long phaseLifetime(String phase) {
        switch (phase) {
            case "listening": return 30000;
            case "thinking":
            case "speaking": return 75000;
            default: return 0;
        }
    }

    private static void dimPreset(byte[] gif, int brightness) {
        if (brightness == 100 || gif.length < 13 || (gif[10] & 128) == 0) return;
        int paletteEnd = 13 + 3 * (2 << (gif[10] & 7));
        if (paletteEnd > gif.length) return;
        for (int i = 13; i < paletteEnd; i++) {
            gif[i] = (byte) ((gif[i] & 255) * brightness / 100);
        }
    }

    private static File dialoguePreset(File directory, String phase, String skin) {
        String filename = phase + ".gif";
        if (skin.matches("[a-z]{1,16}") && !skin.equals("classic")) {
            File custom = new File(new File(new File(directory, "skins"), skin), filename);
            if (custom.isFile()) return custom;
        }
        return new File(directory, filename);
    }

    private static byte[] speechSnapshot() throws IOException {
        byte[] frame = new byte[25 * 16];
        try (LocalSocket socket = new LocalSocket()) {
            socket.connect(new LocalSocketAddress(FACE_SOCKET, LocalSocketAddress.Namespace.ABSTRACT));
            socket.setSoTimeout(150);
            DataInputStream input = new DataInputStream(socket.getInputStream());
            if (input.readUnsignedByte() == 1) return null;
            input.readFully(frame);
        }
        return encodeSnapshot(frame);
    }

    static byte[] encodeSnapshot(byte[] frame) throws IOException {
        if (frame.length != 25 * 16) throw new IOException("Invalid LED frame");
        ByteArrayOutputStream gif = new ByteArrayOutputStream();
        gif.write("GIF89a".getBytes(StandardCharsets.US_ASCII));
        gif.write(new byte[]{25, 0, 16, 0, (byte) 0xf7, 0, 0});
        for (int gray = 0; gray < 256; gray++) {
            gif.write(gray);
            gif.write(gray);
            gif.write(gray);
        }
        gif.write(new byte[]{0x21, (byte) 0xf9, 4, 4, (byte) 160, 0, 0, 0});
        gif.write(new byte[]{0x2c, 0, 0, 0, 0, 25, 0, 16, 0, 0, 8});
        ByteArrayOutputStream codes = new ByteArrayOutputStream();
        int buffer = 0;
        int bits = 0;
        // Clear the LZW dictionary halfway through so the code width stays at nine bits.
        for (int i = 0; i < frame.length + 3; i++) {
            int code = i == 0 || i == 251 ? 256
                    : i == frame.length + 2 ? 257 : frame[i - (i < 251 ? 1 : 2)] & 255;
            buffer |= code << bits;
            bits += 9;
            while (bits >= 8) {
                codes.write(buffer & 255);
                buffer >>>= 8;
                bits -= 8;
            }
        }
        if (bits != 0) codes.write(buffer);
        byte[] packed = codes.toByteArray();
        for (int offset = 0; offset < packed.length; offset += 255) {
            int length = Math.min(255, packed.length - offset);
            gif.write(length);
            gif.write(packed, offset, length);
        }
        gif.write(0);
        gif.write(0x3b);
        return gif.toByteArray();
    }

    private static void followDialogue(File directory, String origin) {
        File mailbox = new File(directory.getParentFile(), "data/plugins-data/max-display-preview.json");
        long observed = -1;
        long phaseUntil = 0;
        long renewAt = 0;
        long retryAt = 0;
        long closedMouthUntil = 0;
        long wakeUntil = 0;
        long request = -1;
        String phase = "";
        boolean enabled = true;
        int brightness = 100;
        String skin = "classic";
        while (!Thread.currentThread().isInterrupted()) {
            try {
                Thread.sleep(60);
                long now = System.currentTimeMillis();
                long modified = mailbox.lastModified();
                if (modified != 0 && modified != observed) {
                    JSONObject state = new JSONObject(new String(
                        Files.readAllBytes(mailbox.toPath()), StandardCharsets.UTF_8));
                    JSONObject lighting = state.optJSONObject("lighting");
                    enabled = lighting == null || lighting.optBoolean("screen", true);
                    brightness = lighting == null ? 100 : Math.max(10, Math.min(100, lighting.optInt("brightness", 100)));
                    skin = lighting == null ? "classic" : lighting.optString("skin", "classic");
                    JSONObject message = state.optJSONObject("display");
                    if (message != null && message.optLong("request", -1) != request) {
                        request = message.optLong("request", -1);
                        long timestamp = message.getLong("timestamp");
                        String previousPhase = phase;
                        phase = message.getString("phase");
                        String source = message.optString("source");
                        if (phase.equals("idle") || phase.equals("speaking")) {
                            wakeUntil = 0;
                        } else if ((phase.equals("listening") || phase.equals("thinking")) && !"after_reply".equals(source)
                                && (previousPhase.isEmpty() || previousPhase.equals("idle")
                                || source.equals("алиса") || source.equals("яндекс") || source.equals("слово"))) {
                            wakeUntil = now + WAKE_INTRO_MS;
                        }
                        closedMouthUntil = previousPhase.equals("speaking")
                                && (phase.equals("thinking") || (phase.equals("listening")
                                && "after_reply".equals(message.optString("source")))) ? timestamp + 1500 : 0;
                        long age = now - timestamp;
                        phaseUntil = age >= 0 && age <= 2500 ? timestamp + phaseLifetime(phase) : 0;
                    }
                    renewAt = 0;
                    observed = modified;
                }
                if (!enabled || now >= phaseUntil || now < renewAt || now < retryAt ||
                    now < manualUntil || !sending.compareAndSet(false, true)) continue;
                try {
                    File presets = new File(directory.getParentFile(), "presets");
                    File preset = dialoguePreset(presets, phase, skin);
                    File wake = new File(preset.getParentFile(), "wake.gif");
                    byte[] gif;
                    try {
                        gif = speechSnapshot();
                        if (gif == null) {
                            renewAt = now + 250;
                            continue;
                        }
                        if (now < wakeUntil && wake.isFile()) {
                            gif = Files.readAllBytes(wake.toPath());
                            dimPreset(gif, brightness);
                        }
                    } catch (IOException noLiveFace) {
                        if (phase.equals("speaking") || now < closedMouthUntil) {
                            renewAt = now + 120;
                            continue;
                        }
                        gif = Files.readAllBytes((now < wakeUntil && wake.isFile() ? wake : preset).toPath());
                        dimPreset(gif, brightness);
                    }
                    ScreenImage image = play(directory, origin, gif);
                    if (claimNativeScreen(directory, image, 450, NATIVE_LEASE_MS, false)) {
                        wakeUntil = 0;
                        renewAt = now + PRESET_RENEW_MS;
                    } else {
                        retryAt = System.currentTimeMillis() + 5000;
                    }
                } catch (Exception unavailable) {
                    retryAt = System.currentTimeMillis() + 5000;
                    if (unavailable instanceof InterruptedException) throw unavailable;
                } finally {
                    sending.set(false);
                }
            } catch (InterruptedException stopped) {
                Thread.currentThread().interrupt();
            } catch (Exception unavailable) {
                // A failed display event is independent of the voice session.
            }
        }
    }

    private static boolean signedIn(String cookie) throws IOException {
        if (cookie == null || cookie.length() > 1500) return false;
        HttpURLConnection request = (HttpURLConnection) new URL("http://127.0.0.1:8080/api/plugins").openConnection();
        try {
            request.setRequestProperty("Cookie", cookie);
            request.setInstanceFollowRedirects(false);
            request.setConnectTimeout(1500);
            request.setReadTimeout(1500);
            return request.getResponseCode() == 200;
        } finally {
            request.disconnect();
        }
    }

    private static void reply(OutputStream output, String status, String message) throws IOException {
        respond(output, status, "text/plain", message.getBytes(StandardCharsets.UTF_8));
    }

    private static boolean isDevice(Socket socket) {
        return socket.getInetAddress().isLoopbackAddress() ||
            socket.getInetAddress().equals(socket.getLocalAddress());
    }

    static String readLine(InputStream input) throws IOException {
        ByteArrayOutputStream line = new ByteArrayOutputStream();
        for (int i = 0; i < 4096; i++) {
            int value = input.read();
            if (value == '\n') return new String(line.toByteArray(), StandardCharsets.US_ASCII);
            if (value < 0) throw new IOException("Incomplete HTTP request");
            if (value != '\r') line.write(value);
        }
        throw new IOException("HTTP line too long");
    }

    private static void respond(OutputStream output, String status, String type, byte[] body) throws IOException {
        String header = "HTTP/1.1 " + status + "\r\n"
            + "Content-Type: " + type + (type.startsWith("text/") ? "; charset=utf-8" : "") + "\r\n"
            + "Content-Length: " + body.length + "\r\n"
            + "Cache-Control: no-store\r\n"
            + "X-Content-Type-Options: nosniff\r\n"
            + "Content-Security-Policy: default-src 'self'; base-uri 'none'; frame-ancestors 'none'\r\n"
            + "Connection: close\r\n\r\n";
        output.write(header.getBytes(StandardCharsets.US_ASCII));
        output.write(body);
        output.flush();
    }
}
