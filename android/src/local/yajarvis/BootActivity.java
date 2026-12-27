package local.yajarvis;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.widget.TextView;

// The microphone foreground service must be started by a visible activity.
// A separate task lets Android return directly to the dashboard afterwards.
public final class BootActivity extends Activity {
    private boolean started;

    @Override
    public void onCreate(Bundle state) {
        super.onCreate(state);
        TextView message = new TextView(this);
        int inset = Math.round(20 * getResources().getDisplayMetrics().density);
        message.setPadding(inset, inset, inset, inset);
        message.setTextSize(18);
        message.setText("YaJarvis · запускаю микрофон…");
        setContentView(message);
    }

    @Override
    public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        if (!focused || started || isFinishing())
            return;
        started = true;
        if (!BootReceiver.enabled(this) || !BootReceiver.hasMic(this) || StationService.running) {
            finish();
            return;
        }
        try {
            startForegroundService(new Intent(this, StationService.class));
            getWindow().getDecorView().postDelayed(this::finish, 900);
        } catch (IllegalStateException | SecurityException denied) {
            startActivity(new Intent(this, MainActivity.class).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
            finish();
        }
    }
}
