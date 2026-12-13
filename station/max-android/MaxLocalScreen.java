import android.util.Base64;
import org.json.JSONObject;
import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;
import java.nio.file.Path;
import java.security.MessageDigest;
import java.security.SecureRandom;
import java.security.cert.CertificateException;
import java.security.cert.X509Certificate;
import java.util.UUID;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLSocket;
import javax.net.ssl.TrustManager;
import javax.net.ssl.X509TrustManager;

final class MaxLocalScreen {
    private static final SecureRandom RANDOM = new SecureRandom();

    static void show(Path runtime, String url) throws Exception {
        JSONObject sequence = new JSONObject(
            "{\"animation_sequence\":[{\"frontal_led_image\":" + JSONObject.quote(url) + "}]}");
        ByteArrayOutputStream directive = new ByteArrayOutputStream();
        writeField(directive, 1, "draw_led_screen");
        writeField(directive, 2, sequence.toString());
        MaxNetwork.sendLocalCommand(runtime, new JSONObject().put("command", "externalCommandBypass")
            .put("data", Base64.encodeToString(directive.toByteArray(), Base64.NO_WRAP)));
    }

    static void send(String token, byte[] pin, JSONObject payload) throws Exception {
        SSLContext ssl = SSLContext.getInstance("TLS");
        ssl.init(null, new TrustManager[]{new X509TrustManager() {
            public X509Certificate[] getAcceptedIssuers() { return new X509Certificate[0]; }
            public void checkClientTrusted(X509Certificate[] chain, String authType) throws CertificateException {
                throw new CertificateException("Client certificates are outside this protocol");
            }
            public void checkServerTrusted(X509Certificate[] chain, String authType) throws CertificateException {
                try {
                    if (chain.length > 0 && MessageDigest.isEqual(pin,
                        MessageDigest.getInstance("SHA-256").digest(chain[0].getEncoded()))) return;
                } catch (Exception error) {
                    throw new CertificateException("Unable to check the Max certificate", error);
                }
                throw new CertificateException("The Max certificate has changed");
            }
        }}, RANDOM);

        try (SSLSocket socket = (SSLSocket) ssl.getSocketFactory().createSocket()) {
            socket.connect(new InetSocketAddress("127.0.0.1", 1961), 2500);
            socket.setSoTimeout(3500);
            DataInputStream input = new DataInputStream(socket.getInputStream());
            OutputStream output = socket.getOutputStream();
            upgrade(input, output);

            String id = UUID.randomUUID().toString();
            JSONObject message = new JSONObject().put("conversationToken", token).put("id", id)
                .put("sentTime", System.currentTimeMillis()).put("payload", payload);
            writeFrame(output, 0x81, message.toString().getBytes(StandardCharsets.UTF_8));

            for (int i = 0; i < 12; i++) {
                int op = input.readUnsignedByte();
                int flags = input.readUnsignedByte();
                if ((flags & 128) != 0) throw new IOException("Unexpected masked server message");
                int length = flags & 127;
                if (length == 126) length = input.readUnsignedShort();
                else if (length == 127) throw new IOException("Speaker response too large");
                byte[] body = new byte[length];
                input.readFully(body);
                int opcode = op & 15;
                if (opcode == 8) throw new IOException("Speaker closed the local session");
                if (opcode == 9) writeFrame(output, 0x8a, body);
                if (opcode != 1) continue;
                JSONObject reply = new JSONObject(new String(body, StandardCharsets.UTF_8));
                if (id.equals(reply.optString("requestId")) || id.equals(reply.optString("id"))) {
                    if ("error".equals(reply.optString("status")) || reply.has("error")) {
                        throw new IOException("Speaker rejected the local request");
                    }
                    return;
                }
            }
            throw new IOException("Speaker did not acknowledge the local request");
        }
    }

    private static void upgrade(DataInputStream input, OutputStream output) throws Exception {
        byte[] nonce = new byte[16];
        RANDOM.nextBytes(nonce);
        String key = Base64.encodeToString(nonce, Base64.NO_WRAP);
        String headers = "GET / HTTP/1.1\r\nHost: 127.0.0.1:1961\r\nUpgrade: websocket\r\n"
            + "Connection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: " + key + "\r\n\r\n";
        output.write(headers.getBytes(StandardCharsets.US_ASCII));
        output.flush();
        if (!MaxDisplayPreview.readLine(input).startsWith("HTTP/1.1 101 ")) {
            throw new IOException("Speaker WebSocket upgrade failed");
        }
        String challenge = key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
        String expected = Base64.encodeToString(MessageDigest.getInstance("SHA-1")
            .digest(challenge.getBytes(StandardCharsets.US_ASCII)), Base64.NO_WRAP);
        boolean accepted = false;
        for (int i = 0; i < 32; i++) {
            String line = MaxDisplayPreview.readLine(input);
            if (line.isEmpty()) {
                if (accepted) return;
                break;
            }
            int colon = line.indexOf(':');
            if (colon > 0 && line.substring(0, colon).equalsIgnoreCase("Sec-WebSocket-Accept")) {
                accepted = expected.equals(line.substring(colon + 1).trim());
            }
        }
        throw new IOException("Missing speaker WebSocket acknowledgement");
    }

    private static void writeField(ByteArrayOutputStream output, int field, String value) throws IOException {
        byte[] data = value.getBytes(StandardCharsets.UTF_8);
        output.write(field << 3 | 2);
        int length = data.length;
        while (length >= 128) {
            output.write((length & 127) | 128);
            length >>>= 7;
        }
        output.write(length);
        output.write(data);
    }

    private static void writeFrame(OutputStream output, int header, byte[] data) throws IOException {
        byte[] mask = new byte[4];
        RANDOM.nextBytes(mask);
        output.write(header);
        if (data.length < 126) output.write(128 | data.length);
        else {
            output.write(128 | 126);
            output.write(data.length >>> 8);
            output.write(data.length & 255);
        }
        output.write(mask);
        byte[] frame = data.clone();
        for (int i = 0; i < frame.length; i++) frame[i] ^= mask[i & 3];
        output.write(frame);
        output.flush();
    }
}
