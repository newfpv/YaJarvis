package local.yajarvis;

import android.Manifest;
import android.app.*;
import android.content.*;
import android.content.pm.PackageManager;
import android.provider.Settings;

public final class BootReceiver extends BroadcastReceiver {
    static final int NOTICE = 2;
    static boolean enabled(Context context) {
        return context.getSharedPreferences("private", Context.MODE_PRIVATE).getBoolean("boot", false);
    }

    static void setEnabled(Context context, boolean enabled) {
        context.getSharedPreferences("private", Context.MODE_PRIVATE)
            .edit()
            .putBoolean("boot", enabled)
            .apply();
        if (!enabled)
            context.getSystemService(NotificationManager.class).cancel(NOTICE);
    }

    static boolean hasMic(Context context) {
        return context.checkSelfPermission(Manifest.permission.RECORD_AUDIO)
            == PackageManager.PERMISSION_GRANTED;
    }

    @Override
    public void onReceive(Context context, Intent intent) {
        if (!Intent.ACTION_BOOT_COMPLETED.equals(intent.getAction()) || !enabled(context)
            || StationService.running)
            return;
        boolean mic = hasMic(context);
        Intent open = new Intent(context, mic ? BootActivity.class : MainActivity.class)
                          .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        // Some launchers silently deny an activity start. Leave a fallback until ready.
        NotificationManager nm = context.getSystemService(NotificationManager.class);
        nm.createNotificationChannel(
            new NotificationChannel("startup", "Автозапуск", NotificationManager.IMPORTANCE_LOW));
        PendingIntent launch = PendingIntent.getActivity(
            context, NOTICE, open, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        if (nm.areNotificationsEnabled()) {
            nm.notify(NOTICE,
                new Notification.Builder(context, "startup")
                    .setSmallIcon(android.R.drawable.ic_btn_speak_now)
                    .setContentTitle("Запустить YaJarvis")
                    .setContentText(mic ? "Нажмите для запуска, если ассистент не включился."
                                        : "Разрешите микрофон для запуска ассистента.")
                    .setContentIntent(launch)
                    .setAutoCancel(true)
                    .build());
        }
        if (mic && Settings.canDrawOverlays(context)) {
            try {
                context.startActivity(open);
            } catch (SecurityException | ActivityNotFoundException ignored) {
            }
        }
    }
}
