import android.bluetooth.BluetoothAdapter;
import android.bluetooth.BluetoothDevice;
import android.bluetooth.BluetoothProfile;
import android.net.wifi.ScanResult;
import android.net.wifi.WifiConfiguration;
import android.net.wifi.WifiInfo;
import android.net.NetworkCapabilities;
import android.net.NetworkRequest;
import android.os.Binder;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.Messenger;
import java.io.BufferedReader;
import java.io.File;
import java.io.IOException;
import java.io.InputStreamReader;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.net.Inet4Address;
import java.net.NetworkInterface;
import java.net.URLDecoder;
import java.net.URL;
import java.net.URLEncoder;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.nio.file.StandardCopyOption;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Comparator;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import javax.net.ssl.HttpsURLConnection;
import org.json.JSONArray;
import org.json.JSONObject;

public final class MaxNetwork {
    private static final String SHELL = "com.android.shell";
    private static final int DISCOVERABLE = 23;
    private static final int A2DP_SINK = 11;

    private static final class Service {
        final Class<?> api;
        final Object binder;

        Service(String name, String type) throws Exception {
            IBinder service = (IBinder) Class.forName("android.os.ServiceManager")
                    .getMethod("getService", String.class).invoke(null, name);
            require(service != null, "Системная служба недоступна");
            api = Class.forName(type);
            binder = Class.forName(type + "$Stub")
                    .getMethod("asInterface", IBinder.class).invoke(null, service);
        }

        Object call(String name, Object... args) throws Exception {
            for (Method method : api.getMethods()) {
                if (!method.getName().equals(name)) continue;
                if (method.getParameterCount() == args.length) return method.invoke(binder, args);
                if (method.getParameterCount() == args.length + 1
                        && method.getParameterTypes()[args.length] == String.class) {
                    Object[] withPackage = java.util.Arrays.copyOf(args, args.length + 1);
                    withPackage[args.length] = SHELL;
                    return method.invoke(binder, withPackage);
                }
            }
            throw new NoSuchMethodException(name);
        }
    }

    private static final class RequestError extends Exception {
        RequestError(String message) { super(message); }
    }

    private static void require(boolean valid, String message) throws RequestError {
        if (!valid) throw new RequestError(message);
    }

    private static String quoted(String value) {
        return "\"" + value.replace("\\", "\\\\").replace("\"", "\\\"") + "\"";
    }

    private static String ssid(String value) {
        if (value == null || value.equals("<unknown ssid>")) return "";
        if (value.length() >= 2 && value.startsWith("\"") && value.endsWith("\"")) {
            return value.substring(1, value.length() - 1).replace("\\\"", "\"").replace("\\\\", "\\");
        }
        return value;
    }

    private static String wifiIp() throws Exception {
        NetworkInterface wlan = NetworkInterface.getByName("wlan0");
        if (wlan != null) {
            for (java.net.InetAddress address : Collections.list(wlan.getInetAddresses())) {
                if (address instanceof Inet4Address) return address.getHostAddress();
            }
        }
        return "";
    }

    @SuppressWarnings("unchecked")
    private static List<WifiConfiguration> profiles(Service wifi) throws Exception {
        Object result = wifi.call("getConfiguredNetworks");
        if (result == null) return Collections.emptyList();
        return (List<WifiConfiguration>) result.getClass().getMethod("getList").invoke(result);
    }

    private static void enableWifi(Service wifi) throws Exception {
        if ((int) wifi.call("getWifiEnabledState") != 3) {
            require((boolean) wifi.call("setWifiEnabled", SHELL, true), "Android не включил Wi-Fi");
            for (int i = 0; i < 20 && (int) wifi.call("getWifiEnabledState") != 3; i++) Thread.sleep(250);
        }
        require((int) wifi.call("getWifiEnabledState") == 3, "Wi-Fi ещё включается");
    }

    private static final class WifiRequest implements AutoCloseable {
        private final HandlerThread callbacks = new HandlerThread("MaxWifiCallback");
        private final Service connectivity;
        private final Object request;

        WifiRequest() throws Exception {
            connectivity = new Service("connectivity", "android.net.IConnectivityManager");
            NetworkRequest desired = new NetworkRequest.Builder()
                    .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                    .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                    .build();
            NetworkCapabilities capabilities = (NetworkCapabilities) NetworkRequest.class
                    .getField("networkCapabilities").get(desired);
            callbacks.start();
            try {
                Messenger messenger = new Messenger(new Handler(callbacks.getLooper()));
                request = connectivity.call("requestNetwork", capabilities, messenger, 0, new Binder(), -1);
                require(request != null, "Android не создал запрос на Wi-Fi");
            } catch (Exception error) {
                callbacks.quitSafely();
                throw error;
            }
        }

        @Override public void close() throws Exception {
            try {
                connectivity.call("releaseNetworkRequest", request);
            } finally {
                callbacks.quitSafely();
            }
        }
    }

    private static boolean ethernetLinked() {
        try {
            return new String(Files.readAllBytes(Paths.get("/sys/class/net/eth0/carrier")),
                    StandardCharsets.US_ASCII).trim().equals("1");
        } catch (IOException unavailable) {
            return false;
        }
    }

    private static void keepWifiWhileWired() throws Exception {
        Service wifi = new Service("wifi", "android.net.wifi.IWifiManager");
        if (!ethernetLinked()) return;
        try (WifiRequest ignored = new WifiRequest()) {
            while (ethernetLinked() && (int) wifi.call("getWifiEnabledState") == 3) {
                Thread.sleep(1000);
            }
        }
    }

    private static void startWifiKeeper() throws IOException {
        if (!ethernetLinked()) return;
        // Keep a Wi-Fi request while Ethernet is Android's preferred network.
        File deviceNull = new File("/dev/null");
        new ProcessBuilder("/system/bin/sh", "-c",
                "umask 077; exec 9>tmp/wifi-hold.lock; flock -n 0 <&9 || exit 0; "
                + "exec nohup bin/max-network wifi-hold")
                .redirectInput(deviceNull).redirectOutput(deviceNull).redirectError(deviceNull).start();
    }

    @SuppressWarnings("unchecked")
    private static JSONArray scan(Service wifi) throws Exception {
        enableWifi(wifi);
        Object started = wifi.call("startScan");
        if (Boolean.TRUE.equals(started)) Thread.sleep(3500);
        List<ScanResult> found = new ArrayList<>((List<ScanResult>) wifi.call("getScanResults"));
        found.sort(Comparator.comparingInt((ScanResult row) -> row.level).reversed());
        JSONArray networks = new JSONArray();
        Set<String> seen = new HashSet<>();
        for (ScanResult row : found) {
            if (row.SSID == null || row.SSID.isEmpty() || !seen.add(row.SSID)) continue;
            String flags = row.capabilities;
            boolean secured = flags.contains("WPA") || flags.contains("WEP") || flags.contains("RSN");
            networks.put(new JSONObject().put("ssid", row.SSID).put("signal", row.level)
                    .put("secured", secured).put("freq", row.frequency));
        }
        return networks;
    }

    private static JSONObject wifi(String action, JSONObject input) throws Exception {
        Service wifi = new Service("wifi", "android.net.wifi.IWifiManager");
        switch (action) {
            case "wifi-status": {
                WifiInfo connection = (WifiInfo) wifi.call("getConnectionInfo");
                int current = connection == null ? -1 : connection.getNetworkId();
                String ip = wifiIp();
                String state = connection == null ? "" : connection.getSupplicantState().name();
                JSONArray saved = new JSONArray();
                for (WifiConfiguration profile : profiles(wifi)) {
                    saved.put(new JSONObject().put("id", profile.networkId).put("ssid", ssid(profile.SSID))
                            .put("current", profile.networkId == current)
                            .put("disabled", profile.status == WifiConfiguration.Status.DISABLED));
                }
                JSONObject status = new JSONObject().put("supported", true)
                    .put("connected", current >= 0 && !ip.isEmpty() && state.equals("COMPLETED"))
                    .put("ssid", current < 0 ? "" : ssid(connection.getSSID()))
                    .put("ip", ip).put("state", state);
                return new JSONObject().put("status", status).put("networks", saved);
            }
            case "wifi-scan":
                return new JSONObject().put("networks", scan(wifi));
            case "wifi-connect": {
                String name = input.optString("ssid");
                String password = input.optString("psk");
                int ssidLength = name.getBytes(StandardCharsets.UTF_8).length;
                require(ssidLength >= 1 && ssidLength <= 32 && !name.matches("(?s).*\\p{Cntrl}.*"),
                        "Имя Wi-Fi должно содержать от 1 до 32 байт");
                boolean hexKey = password.matches("[0-9A-Fa-f]{64}");
                require(password.isEmpty() || hexKey || (password.length() >= 8 && password.length() <= 63
                                && password.matches("[ -~]+")),
                        "Пароль WPA/WPA2 должен содержать 8–63 печатных ASCII-символа");
                enableWifi(wifi);
                List<WifiConfiguration> before = profiles(wifi);
                boolean created = false;
                int id = -1;
                if (input.has("id")) {
                    for (WifiConfiguration profile : before) {
                        if (profile.networkId == input.getInt("id") && name.equals(ssid(profile.SSID))) {
                            id = profile.networkId;
                            break;
                        }
                    }
                    require(id >= 0, "Сохранённая сеть не найдена");
                } else {
                    WifiConfiguration profile = new WifiConfiguration();
                    profile.SSID = quoted(name);
                    profile.hiddenSSID = input.optBoolean("hidden");
                    profile.allowedKeyManagement.set(password.isEmpty()
                            ? WifiConfiguration.KeyMgmt.NONE : WifiConfiguration.KeyMgmt.WPA_PSK);
                    if (!password.isEmpty()) profile.preSharedKey = hexKey ? password : quoted(password);
                    id = (int) wifi.call("addOrUpdateNetwork", profile);
                    require(id >= 0, "Android не сохранил параметры сети");
                    final int target = id;
                    created = before.stream().noneMatch(saved -> saved.networkId == target);
                }
                boolean connected = false;
                try (WifiRequest ignored = new WifiRequest()) {
                    require((boolean) wifi.call("enableNetwork", id, true), "Android не выбрал сеть");
                    wifi.call("reconnect");
                    for (int i = 0; i < 24; i++) {
                        WifiInfo connection = (WifiInfo) wifi.call("getConnectionInfo");
                        String ip = wifiIp();
                        if (connection != null && id == connection.getNetworkId()
                                && connection.getSupplicantState().name().equals("COMPLETED") && !ip.isEmpty()) {
                            connected = true;
                            startWifiKeeper();
                            return success("Wi-Fi подключён").put("ip", ip);
                        }
                        Thread.sleep(500);
                    }
                    throw new RequestError("Колонка пока не получила IP по Wi-Fi. Проверьте пароль и сигнал");
                } finally {
                    if (created && !connected) {
                        require((boolean) wifi.call("removeNetwork", id), "Android не удалил временный профиль Wi-Fi");
                    }
                }
            }
            default:
                throw new RequestError("Неизвестная команда Wi-Fi");
        }
    }

    private static JSONObject btStatus(BluetoothAdapter adapter) throws Exception {
        boolean powered = adapter.isEnabled();
        boolean discoverable = powered && adapter.getScanMode() == DISCOVERABLE;
        JSONArray connected = new JSONArray();
        if (powered && adapter.getProfileConnectionState(A2DP_SINK) == BluetoothProfile.STATE_CONNECTED) {
            Method isConnected = BluetoothDevice.class.getMethod("isConnected");
            for (BluetoothDevice device : adapter.getBondedDevices()) {
                if (Boolean.TRUE.equals(isConnected.invoke(device))) {
                    String name = device.getName();
                    connected.put(name == null ? device.getAddress() : name);
                }
            }
        }
        return new JSONObject().put("supported", true).put("powered", powered)
                .put("discoverable", discoverable).put("pairable", discoverable)
                .put("alias", adapter.getName()).put("connected", connected).put("can_rename", false);
    }

    private static String refreshStationToken(Path runtime) throws Exception {
        Path identityFile = runtime.resolve("display/station-id");
        require(Files.isRegularFile(identityFile), "Локальное сопряжение Макса ещё не настроено");
        List<String> identity = Files.readAllLines(identityFile, StandardCharsets.US_ASCII);
        JSONObject plugins = new JSONObject(new String(Files.readAllBytes(runtime.resolve("data/plugins.json")),
                StandardCharsets.UTF_8));
        JSONObject music = plugins.optJSONObject("yandex-music");
        JSONObject settings = music == null ? null : music.optJSONObject("settings");
        String oauth = settings == null ? "" : settings.optString("token").trim();
        java.util.regex.Matcher redirect = java.util.regex.Pattern.compile("(?:[?#&])access_token=([^&#\\s]+)").matcher(oauth);
        oauth = redirect.find() ? URLDecoder.decode(redirect.group(1), "UTF-8")
                : oauth.replaceFirst("(?i)^(OAuth|Bearer)\\s+", "");
        require(identity.size() == 2 && !identity.get(0).isEmpty() && !identity.get(1).isEmpty(),
                "Не удалось определить устройство Яндекса");
        require(!oauth.isEmpty(), "Для обновления локального доступа Макса подключите Яндекс Музыку в панели");

        String query = "device_id=" + URLEncoder.encode(identity.get(0), "UTF-8")
                + "&platform=" + URLEncoder.encode(identity.get(1), "UTF-8");
        HttpsURLConnection connection = (HttpsURLConnection) new URL(
                "https://quasar.yandex.net/glagol/token?" + query).openConnection();
        connection.setInstanceFollowRedirects(false);
        connection.setConnectTimeout(3500);
        connection.setReadTimeout(3500);
        connection.setRequestProperty("Authorization", "OAuth " + oauth);
        connection.setRequestProperty("User-Agent", "YandexMusic");
        try {
            require(connection.getResponseCode() == 200, "Яндекс не обновил локальный доступ Макса");
            try (BufferedReader input = new BufferedReader(new InputStreamReader(
                    connection.getInputStream(), StandardCharsets.UTF_8))) {
                char[] buffer = new char[1024];
                StringBuilder body = new StringBuilder();
                for (int length; (length = input.read(buffer)) != -1; ) {
                    require(body.length() + length <= 8192, "Ответ Яндекса слишком большой");
                    body.append(buffer, 0, length);
                }
                JSONObject reply = new JSONObject(body.toString());
                String token = reply.optString("token");
                require(reply.optString("status").equals("ok") && !token.trim().isEmpty(),
                        "Яндекс не выдал локальный токен Макса");
                return token;
            }
        } finally {
            connection.disconnect();
        }
    }

    static void sendLocalCommand(Path runtime, JSONObject command) throws Exception {
        Path cache = runtime.resolve("display/station-auth");
        Path pinFile = runtime.resolve("display/station-pin");
        List<String> cached = Files.isRegularFile(cache)
                ? Files.readAllLines(cache, StandardCharsets.US_ASCII) : Collections.emptyList();
        require(cached.size() == 2 || Files.isRegularFile(pinFile), "Локальное сопряжение Макса ещё не настроено");
        String fingerprint = cached.size() == 2
                ? cached.get(1) : new String(Files.readAllBytes(pinFile), StandardCharsets.US_ASCII).trim();
        byte[] pin = android.util.Base64.decode(fingerprint, android.util.Base64.DEFAULT);
        require(pin.length == 32, "Отпечаток сертификата Макса должен содержать 32 байта");
        boolean sent = false;
        if (cached.size() == 2) {
            try {
                MaxLocalScreen.send(cached.get(0), pin, command);
                sent = true;
            } catch (IOException firstFailure) {
                if (!Files.isRegularFile(runtime.resolve("display/station-id"))) throw firstFailure;
            }
        }
        if (!sent) {
            String token = refreshStationToken(runtime);
            MaxLocalScreen.send(token, pin, command);
            Path updated = Files.createTempFile(cache.getParent(), "station-auth-", ".tmp");
            try {
                Files.write(updated, java.util.Arrays.asList(token, fingerprint), StandardCharsets.US_ASCII);
                Files.move(updated, cache, StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING);
            } finally {
                Files.deleteIfExists(updated);
            }
        }
    }

    private static void setSpeakerBluetooth(BluetoothAdapter adapter, boolean pairing) throws Exception {
        sendLocalCommand(Paths.get("."), new JSONObject()
                .put("command", "sendText")
                .put("text", pairing ? "Алиса, включи Bluetooth" : "Алиса, выключи Bluetooth"));
        for (int i = 0; i < 28; i++) {
            JSONObject state = btStatus(adapter);
            if (pairing ? state.getBoolean("discoverable")
                    : !state.getBoolean("discoverable") && state.getJSONArray("connected").length() == 0) return;
            Thread.sleep(250);
        }
        throw new RequestError(pairing ? "Макс не вошёл в режим сопряжения"
                : "Макс не завершил режим Bluetooth-колонки");
    }

    private static JSONObject bluetooth(String action) throws Exception {
        BluetoothAdapter adapter = BluetoothAdapter.getDefaultAdapter();
        require(adapter != null, "Android не нашёл Bluetooth-адаптер");
        if (action.equals("bt-status")) return btStatus(adapter);
        String message;
        if (action.equals("bt-off")) {
            setSpeakerBluetooth(adapter, false);
            message = "Режим Bluetooth-колонки выключен";
        } else if (action.equals("bt-pair")) {
            setSpeakerBluetooth(adapter, true);
            message = "Макс готов к сопряжению по Bluetooth";
        } else {
            throw new RequestError("Прошивка Макса не позволяет менять имя Bluetooth из панели");
        }
        return success(message).put("status", btStatus(adapter));
    }

    private static JSONObject success(String message) throws Exception {
        return new JSONObject().put("ok", true).put("message", message);
    }

    public static void main(String[] args) throws Exception {
        try {
            String json = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.UTF_8)).readLine();
            JSONObject input = json == null || json.equals("null") ? new JSONObject() : new JSONObject(json);
            String action = args[0];
            if (action.equals("wifi-hold")) {
                keepWifiWhileWired();
                return;
            }
            System.out.println(action.startsWith("wifi-") ? wifi(action, input) : bluetooth(action));
        } catch (RequestError error) {
            System.out.println(new JSONObject().put("error", error.getMessage()));
        } catch (Exception error) {
            Throwable cause = error instanceof InvocationTargetException ? error.getCause() : error;
            System.err.println("MaxNetwork " + args[0] + " failed: " + cause.getClass().getSimpleName());
            System.out.println(new JSONObject().put("error", "Служба Android не выполнила команду"));
        }
    }
}
