package local.yajarvis;

import android.Manifest;
import android.app.Activity;
import android.app.AlertDialog;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.res.ColorStateList;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.RippleDrawable;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.provider.Settings;
import android.view.Gravity;
import android.view.View;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

public final class MainActivity extends Activity {
    private static final int BACKGROUND = 0xff101619;
    private static final int SURFACE = 0xff1a2528;
    private static final int BORDER = 0xff344447;
    private static final int TEXT = 0xffeff8f5;
    private static final int MUTED = 0xffb3c6c1;
    private static final int ACCENT = 0xff91e8cd;
    private static final int INK = 0xff102822;
    private static final int MIC_REQUEST = 100;
    private static final int NOTIFICATION_REQUEST = 101;

    private final Handler handler = new Handler(Looper.getMainLooper());
    private final Runnable tick = new Runnable() {
        @Override
        public void run() {
            updateControls();
            handler.postDelayed(this, 300);
        }
    };
    private TextView address;
    private TextView settings;
    private TextView status;
    private TextView detail;
    private TextView power;
    private TextView talk;
    private View microphone;
    private View notifications;
    private View overlay;
    private TextView guidance;
    private boolean startAfterPermission;
    private long launchingUntil;
    private String error;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        startAfterPermission =
            savedInstanceState != null && savedInstanceState.getBoolean("startAfterPermission");
        getWindow().setStatusBarColor(BACKGROUND);
        getWindow().setNavigationBarColor(BACKGROUND);
        getWindow().getDecorView().setSystemUiVisibility(0);

        ScrollView scroll = new ScrollView(this);
        scroll.setBackgroundColor(BACKGROUND);
        scroll.setFillViewport(true);
        scroll.setClipToPadding(false);
        scroll.setOnApplyWindowInsetsListener((view, insets) -> {
            if (Build.VERSION.SDK_INT >= 30) {
                android.graphics.Insets bars = insets.getInsets(android.view.WindowInsets.Type.systemBars()
                    | android.view.WindowInsets.Type.displayCutout());
                view.setPadding(bars.left, bars.top, bars.right, bars.bottom);
            } else {
                view.setPadding(insets.getSystemWindowInsetLeft(), insets.getSystemWindowInsetTop(),
                    insets.getSystemWindowInsetRight(), insets.getSystemWindowInsetBottom());
            }
            return insets;
        });

        LinearLayout wrapper = new LinearLayout(this);
        wrapper.setGravity(Gravity.TOP | Gravity.CENTER_HORIZONTAL);
        scroll.addView(wrapper);
        LinearLayout page = column();
        boolean wide = getResources().getConfiguration().screenWidthDp >= 620;
        page.setPadding(dp(20), dp(14), dp(20), dp(16));
        int screenWidth = getResources().getDisplayMetrics().widthPixels;
        wrapper.addView(page, new LinearLayout.LayoutParams(Math.min(dp(wide ? 880 : 510), screenWidth), -2));
        setContentView(scroll);

        add(page, label("YaJarvis", 28, TEXT, true), 0);
        LinearLayout row = column();
        if (wide)
            row.setOrientation(LinearLayout.HORIZONTAL);
        add(page, row, 12);
        LinearLayout card = column();
        LinearLayout network = column();
        for (LinearLayout block : new LinearLayout[] {card, network}) {
            block.setBackground(shape(SURFACE, 20, BORDER));
            block.setPadding(dp(16), dp(14), dp(16), dp(14));
            LinearLayout.LayoutParams layout =
                wide ? new LinearLayout.LayoutParams(0, -1, 1) : new LinearLayout.LayoutParams(-1, -2);
            if (block == network) {
                if (wide)
                    layout.leftMargin = dp(12);
                else
                    layout.topMargin = dp(12);
            }
            row.addView(block, layout);
        }
        status = label("", 20, TEXT, true);
        status.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
        add(card, status, 0);
        detail = label("", 15, MUTED, false);
        add(card, detail, 7);
        power = button("Запустить", true, () -> {
            error = null;
            if (StationService.running) {
                launchingUntil = 0;
                stopService(new Intent(this, StationService.class));
                updateControls();
            } else if (hasMicrophone()) {
                launch();
            } else {
                explainMicrophone(true);
            }
        });
        add(card, power, 12);
        talk = button("Позвать", false, () -> {
            if (!StationService.running || !StationService.ready)
                return;
            try {
                startService(new Intent(this, StationService.class).setAction("talk"));
            } catch (IllegalStateException | SecurityException ex) {
                error = "Не удалось начать голосовой сеанс.";
                updateControls();
            }
        });
        add(card, talk, 9);
        add(network, label("Панель управления", 20, TEXT, true), 0);
        add(network, label("С другого устройства в этой сети", 14, MUTED, false), 6);
        address = label("", 17, ACCENT, true);
        address.setTextIsSelectable(true);
        add(network, address, 5);
        settings =
            button("Открыть настройки", true, () -> startActivity(new Intent(this, PanelActivity.class)));
        add(network, settings, 12);
        android.widget.CheckBox boot = new android.widget.CheckBox(this);
        boot.setText("Автозапуск после загрузки Android");
        boot.setTextColor(TEXT);
        boot.setTextSize(15);
        boot.setMinHeight(dp(48));
        boot.setButtonTintList(ColorStateList.valueOf(ACCENT));
        boot.setChecked(BootReceiver.enabled(this));
        boot.setOnCheckedChangeListener((box, enabled) -> {
            BootReceiver.setEnabled(this, enabled);
            if (enabled && !hasMicrophone())
                explainMicrophone(false);
        });
        add(network, boot, 7);
        guidance = label("Разрешения Android", 15, MUTED, true);
        add(page, guidance, 24);
        microphone = button("Микрофон", false, () -> explainMicrophone(false));
        add(page, microphone, 9);
        notifications = button("Уведомления", false, () -> explainNotifications());
        add(page, notifications, 9);
        overlay = button("Показ поверх приложений", false,
            ()
                -> new AlertDialog.Builder(this)
                       .setTitle("Показ поверх приложений")
                       .setMessage("Разрешите показ, чтобы видеть, когда YaJarvis слушает, обрабатывает "
                                   + "запрос или отвечает, даже если открыто другое приложение.")
                       .setNegativeButton("Отмена", null)
                       .setPositiveButton("Настройки",
                           (dialog, which)
                               -> openSettings(
                                   new Intent(Settings.ACTION_MANAGE_OVERLAY_PERMISSION, packageUri())))
                       .show());
        add(page, overlay, 9);
        updateControls();
    }

    @Override
    protected void onResume() {
        super.onResume();
        handler.post(tick);
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus)
            finishPermissionLaunch();
    }

    @Override
    protected void onPause() {
        handler.removeCallbacks(tick);
        super.onPause();
    }

    @Override
    protected void onSaveInstanceState(Bundle outState) {
        outState.putBoolean("startAfterPermission", startAfterPermission);
        super.onSaveInstanceState(outState);
    }

    @Override
    public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        if (requestCode == MIC_REQUEST) {
            if (!hasMicrophone())
                startAfterPermission = false;
            if (hasWindowFocus())
                finishPermissionLaunch();
        }
        updateControls();
    }

    private void finishPermissionLaunch() {
        if (startAfterPermission && hasMicrophone()) {
            startAfterPermission = false;
            launch();
        }
    }

    private boolean hasMicrophone() {
        return checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED;
    }

    private boolean needsNotifications() {
        return Build.VERSION.SDK_INT >= 33
            && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
            != PackageManager.PERMISSION_GRANTED;
    }

    private void explainMicrophone(boolean launchWhenGranted) {
        new AlertDialog.Builder(this)
            .setTitle("Доступ к микрофону")
            .setMessage("После запуска YaJarvis слушает слово «Джарвис» на устройстве, в том числе в фоне. "
                        + "После активации разговор передаётся выбранному сервису. Остановить микрофон можно "
                        + "из уведомления.")
            .setNegativeButton("Отмена", null)
            .setNeutralButton("Настройки",
                (dialog, which) -> {
                    startAfterPermission = launchWhenGranted;
                    openSettings(new Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, packageUri()));
                })
            .setPositiveButton("Разрешить",
                (dialog, which) -> {
                    startAfterPermission = launchWhenGranted;
                    requestPermissions(new String[] {Manifest.permission.RECORD_AUDIO}, MIC_REQUEST);
                })
            .show();
    }

    private void explainNotifications() {
        new AlertDialog.Builder(this)
            .setTitle("Уведомления YaJarvis")
            .setMessage("По уведомлению можно увидеть, когда ассистент работает в фоне.")
            .setNegativeButton("Отмена", null)
            .setNeutralButton("Настройки",
                (dialog, which)
                    -> openSettings(new Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                                        .putExtra(Settings.EXTRA_APP_PACKAGE, getPackageName())))
            .setPositiveButton("Разрешить",
                (dialog, which)
                    -> requestPermissions(
                        new String[] {Manifest.permission.POST_NOTIFICATIONS}, NOTIFICATION_REQUEST))
            .show();
    }

    private Uri packageUri() {
        return Uri.fromParts("package", getPackageName(), null);
    }

    private void openSettings(Intent intent) {
        try {
            startActivity(intent);
        } catch (android.content.ActivityNotFoundException ex) {
            startActivity(new Intent(Settings.ACTION_SETTINGS));
        }
    }

    private void launch() {
        if (StationService.running || launchingUntil > SystemClock.uptimeMillis())
            return;
        error = null;
        try {
            startForegroundService(new Intent(this, StationService.class));
            launchingUntil = SystemClock.uptimeMillis() + 2500;
        } catch (IllegalStateException | SecurityException ex) {
            error = "Не удалось запустить ассистента.";
        }
        updateControls();
    }

    private void updateControls() {
        boolean running = StationService.running;
        boolean ready = running && StationService.ready;
        if (running)
            launchingUntil = 0;
        boolean launching = launchingUntil > SystemClock.uptimeMillis();
        String title = ready ? "Готов к разговору" : running ? "Ассистент работает" : "Ассистент выключен";
        if (launching)
            title = "Запускается…";
        setText(status, title);
        status.setTextColor(ready ? ACCENT : TEXT);
        String serviceStatus = StationService.status;
        String description = "Запустите ассистента, чтобы пользоваться голосом.";
        if (launching)
            description = "Подготовка голосовой службы Android.";
        if (running)
            description = "Нажмите «Позвать», чтобы начать разговор.";
        if ((running || (serviceStatus != null && serviceStatus.startsWith("Ошибка")))
            && serviceStatus != null && !serviceStatus.trim().isEmpty())
            description = serviceStatus;
        if (error != null)
            description = error;
        setText(detail, description);
        setText(power, running ? "Остановить" : "Запустить");
        power.setEnabled(!launching);
        power.setAlpha(launching ? .5f : 1f);
        talk.setEnabled(ready);
        talk.setAlpha(ready ? 1f : .45f);
        String url = StationService.panelUrl;
        setText(address,
            !ready              ? "После запуска службы"
                : url.isEmpty() ? "Нет адреса в локальной сети"
                                : url);
        settings.setEnabled(ready);
        settings.setAlpha(ready ? 1f : .45f);
        boolean micNeeded = !hasMicrophone();
        boolean notificationsNeeded = needsNotifications();
        boolean overlayNeeded = !Settings.canDrawOverlays(this);
        microphone.setVisibility(micNeeded ? View.VISIBLE : View.GONE);
        notifications.setVisibility(notificationsNeeded ? View.VISIBLE : View.GONE);
        overlay.setVisibility(overlayNeeded ? View.VISIBLE : View.GONE);
        guidance.setVisibility(micNeeded || notificationsNeeded || overlayNeeded ? View.VISIBLE : View.GONE);
    }

    private static void setText(TextView view, String text) {
        if (!text.contentEquals(view.getText()))
            view.setText(text);
    }

    private LinearLayout column() {
        LinearLayout layout = new LinearLayout(this);
        layout.setOrientation(LinearLayout.VERTICAL);
        return layout;
    }

    private void add(LinearLayout layout, View view, int topMargin) {
        LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(-1, -2);
        params.topMargin = dp(topMargin);
        layout.addView(view, params);
    }

    private TextView label(String text, int size, int color, boolean strong) {
        TextView view = new TextView(this);
        view.setText(text);
        view.setTextSize(size);
        view.setTextColor(color);
        view.setTypeface(Typeface.create(strong ? "sans-serif-medium" : "sans-serif", Typeface.NORMAL));
        return view;
    }

    private TextView button(String title, boolean primary, Runnable click) {
        android.widget.Button button = new android.widget.Button(this);
        button.setText(title);
        button.setTextSize(16);
        button.setTextColor(primary ? INK : TEXT);
        button.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        button.setAllCaps(false);
        button.setGravity(Gravity.CENTER);
        button.setMinHeight(dp(50));
        button.setPadding(dp(14), dp(10), dp(14), dp(10));
        button.setStateListAnimator(null);
        button.setBackgroundTintList(null);
        button.setBackground(new RippleDrawable(ColorStateList.valueOf(primary ? 0x32102822 : 0x4091e8cd),
            shape(primary ? ACCENT : SURFACE, 14, primary ? Color.TRANSPARENT : BORDER), null));
        button.setOnClickListener(v -> click.run());
        return button;
    }

    private GradientDrawable shape(int color, int radius, int stroke) {
        GradientDrawable drawable = new GradientDrawable();
        drawable.setColor(color);
        drawable.setCornerRadius(dp(radius));
        if (stroke != Color.TRANSPARENT)
            drawable.setStroke(dp(1), stroke);
        return drawable;
    }

    private int dp(float value) {
        return Math.round(value * getResources().getDisplayMetrics().density);
    }
}
