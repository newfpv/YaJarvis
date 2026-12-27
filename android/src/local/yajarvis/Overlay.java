package local.yajarvis;

import android.animation.ValueAnimator;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.res.ColorStateList;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.PixelFormat;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.RippleDrawable;
import android.os.Build;
import android.os.PowerManager;
import android.provider.Settings;
import android.text.TextUtils;
import android.view.Gravity;
import android.view.View;
import android.view.WindowManager;
import android.view.animation.DecelerateInterpolator;
import android.view.animation.LinearInterpolator;
import android.widget.LinearLayout;
import android.widget.TextView;

import java.util.function.Consumer;

final class Overlay {
    enum State {
        LISTENING("Слушаю", "", 0xff91e8cd),
        THINKING("Думаю", "…", 0xffd5bdff),
        SPEAKING("Отвечаю", "", 0xffa4d5ff),
        CONNECTING("Подключаюсь", "↗", 0xffffd09d),
        BLUETOOTH("Bluetooth", "↔", 0xffa4d5ff),
        ERROR("Ошибка", "!", 0xffffa7ac),
        MUTED("Микрофон выключен", "−", 0xffd0d5d6),
        TIMER("Таймер", "◷", 0xffffd09d),
        TIMER_PAUSED("Таймер на паузе", "Ⅱ", 0xffffd09d),
        TIMER_RINGING("Таймер завершён", "◷", 0xffffa7ac),
        ALARM("Будильник", "◷", 0xffffa7ac),
        REMINDER("Напоминание", "◷", 0xffffd09d),
        MUSIC_LOADING("Загрузка…", "♪", 0xffa4d5ff),
        MUSIC("Музыка", "♪", 0xffa4d5ff),
        MUSIC_PAUSED("На паузе", "Ⅱ", 0xffa4d5ff);

        final String title;
        final String glyph;
        final int color;

        State(String title, String glyph, int color) {
            this.title = title;
            this.glyph = glyph;
            this.color = color;
        }
    }

    private final Context context;
    private final WindowManager windows;
    private final Consumer<String> action;
    private final BroadcastReceiver screen = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            interactive = Intent.ACTION_SCREEN_ON.equals(intent.getAction());
            render();
        }
    };
    private LinearLayout pill;
    private Wave wave;
    private TextView icon;
    private TextView label;
    private TextView detail;
    private LinearLayout controls;
    private WindowManager.LayoutParams windowParams;
    private ValueAnimator animation;
    private State state;
    private String value = "";
    private State visibleState;
    private String visibleValue;
    private boolean interactive;

    Overlay(Context context, Consumer<String> action) {
        this.context = context;
        this.action = action;
        windows = context.getSystemService(WindowManager.class);
        interactive = context.getSystemService(PowerManager.class).isInteractive();
        IntentFilter filter = new IntentFilter(Intent.ACTION_SCREEN_ON);
        filter.addAction(Intent.ACTION_SCREEN_OFF);
        if (Build.VERSION.SDK_INT >= 33) {
            context.registerReceiver(screen, filter, Context.RECEIVER_NOT_EXPORTED);
        } else {
            context.registerReceiver(screen, filter);
        }
    }

    void show(State state, String value) {
        this.state = state;
        this.value = value;
        render();
    }

    void close() {
        context.unregisterReceiver(screen);
        hide();
    }

    private void render() {
        if (state == null || !interactive || windows == null || !Settings.canDrawOverlays(context)) {
            hide();
            return;
        }

        boolean fresh = pill == null;
        if (fresh)
            createView();
        if (state != visibleState) {
            // Keep transport buttons under the same finger after pause/resume.
            boolean music =
                state == State.MUSIC_LOADING || state == State.MUSIC || state == State.MUSIC_PAUSED;
            label.setMinWidth(music ? dp(112) : 0);
            label.setText(state.title);
            boolean animated = state.glyph.isEmpty();
            wave.color = state.color;
            wave.invalidate();
            wave.setVisibility(animated ? View.VISIBLE : View.GONE);
            icon.setVisibility(animated ? View.GONE : View.VISIBLE);
            icon.setTextColor(state.color);
            icon.setText(state.glyph);
            detail.setTypeface(
                state == State.TIMER || state == State.TIMER_PAUSED ? Typeface.MONOSPACE : Typeface.DEFAULT);
            detail.setTextColor(state.color);
            if (animated)
                startWave();
            else
                stopWave();
            updateControls();
            visibleState = state;
        }
        if (!value.equals(visibleValue)) {
            detail.setText(value);
            detail.setVisibility(value.isEmpty() ? View.GONE : View.VISIBLE);
            visibleValue = value;
        }
        if (fresh)
            attach();
        else
            updateWindowFlags();
    }

    private void hide() {
        stopWave();
        if (pill != null) {
            pill.animate().cancel();
            try {
                windows.removeViewImmediate(pill);
            } catch (IllegalArgumentException ignored) {
                // The system can remove the overlay after permission is revoked.
            }
            pill = null;
            wave = null;
            icon = null;
            label = null;
            detail = null;
            controls = null;
            windowParams = null;
        }
        visibleState = null;
        visibleValue = null;
    }

    private void createView() {
        pill = new LinearLayout(context);
        pill.setOrientation(LinearLayout.HORIZONTAL);
        pill.setGravity(Gravity.CENTER_VERTICAL);
        pill.setMinimumHeight(dp(44));
        pill.setPadding(dp(13), dp(4), dp(8), dp(4));
        GradientDrawable background = new GradientDrawable();
        background.setColor(0xff101f21);
        background.setCornerRadius(dp(28));
        background.setStroke(dp(1), 0xff58746e);
        pill.setBackground(background);
        pill.setElevation(dp(6));

        wave = new Wave();
        wave.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        pill.addView(wave, new LinearLayout.LayoutParams(dp(29), dp(24)));
        icon = new TextView(context);
        icon.setGravity(Gravity.CENTER);
        icon.setTextSize(20);
        icon.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        icon.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        pill.addView(icon, new LinearLayout.LayoutParams(dp(29), dp(24)));

        LinearLayout text = new LinearLayout(context);
        text.setOrientation(LinearLayout.VERTICAL);
        LinearLayout.LayoutParams textParams = new LinearLayout.LayoutParams(-2, -2, 1f);
        textParams.setMarginStart(dp(7));
        textParams.setMarginEnd(dp(8));
        pill.addView(text, textParams);

        label = new TextView(context);
        label.setTextColor(0xfff4fffb);
        label.setTextSize(15);
        label.setSingleLine(true);
        label.setEllipsize(TextUtils.TruncateAt.END);
        label.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        label.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
        text.addView(label, new LinearLayout.LayoutParams(-2, -2));

        detail = new TextView(context);
        detail.setTextSize(14);
        detail.setSingleLine(true);
        detail.setEllipsize(TextUtils.TruncateAt.END);
        detail.setMaxWidth(Math.min(dp(180), context.getResources().getDisplayMetrics().widthPixels / 3));
        text.addView(detail, new LinearLayout.LayoutParams(-2, -2));

        controls = new LinearLayout(context);
        pill.addView(controls, new LinearLayout.LayoutParams(-2, -2));
    }

    private void updateControls() {
        controls.removeAllViews();
        switch (state) {
            case TIMER:
            case TIMER_PAUSED:
            case TIMER_RINGING:
            case ALARM:
            case REMINDER:
                addControl("■", "Остановить сигнал или таймер", "timerStop");
                break;
            case CONNECTING:
            case LISTENING:
            case THINKING:
            case SPEAKING:
                addControl("■", "Остановить голосового ассистента", "voiceStop");
                break;
            case MUSIC_LOADING:
            case MUSIC:
            case MUSIC_PAUSED:
                addControl("⏮\uFE0E", "Предыдущий трек", "prev");
                if (state == State.MUSIC_PAUSED) {
                    addControl("▶\uFE0E", "Продолжить воспроизведение", "resume");
                } else {
                    addControl("Ⅱ", "Приостановить воспроизведение", "pause");
                }
                addControl("⏭\uFE0E", "Следующий трек", "next");
                addControl("■", "Остановить музыку", "stop");
                break;
            default:
                break;
        }
        controls.setVisibility(controls.getChildCount() == 0 ? View.GONE : View.VISIBLE);
    }

    private void updateWindowFlags() {
        int flags = windowFlags();
        if (windowParams.flags == flags)
            return;
        windowParams.flags = flags;
        try {
            windows.updateViewLayout(pill, windowParams);
        } catch (IllegalArgumentException | SecurityException ex) {
            hide();
        }
    }

    private void addControl(String glyph, String description, String command) {
        TextView button = new TextView(context);
        button.setGravity(Gravity.CENTER);
        button.setText(glyph);
        button.setTextSize(18);
        button.setTextColor(0xfff4fffb);
        button.setContentDescription(description);
        button.setAccessibilityDelegate(new View.AccessibilityDelegate() {
            @Override
            public void onInitializeAccessibilityNodeInfo(
                View view, android.view.accessibility.AccessibilityNodeInfo info) {
                super.onInitializeAccessibilityNodeInfo(view, info);
                info.setClassName(android.widget.Button.class.getName());
            }
        });
        GradientDrawable mask = new GradientDrawable();
        mask.setColor(0xffffffff);
        mask.setCornerRadius(dp(24));
        button.setBackground(new RippleDrawable(ColorStateList.valueOf(0x33ffffff), null, mask));
        button.setOnClickListener(view -> action.accept(command));
        controls.addView(button, new LinearLayout.LayoutParams(dp(48), dp(48)));
    }

    private int windowFlags() {
        return WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE | WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL
            | (controls.getChildCount() == 0 ? WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE : 0);
    }

    private void attach() {
        WindowManager.LayoutParams params = new WindowManager.LayoutParams(-2, -2,
            WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY, windowFlags(), PixelFormat.TRANSLUCENT);
        params.gravity = Gravity.TOP | Gravity.CENTER_HORIZONTAL;
        params.y = dp(12);
        // Android 12+ permits touches through a single overlay at this opacity.
        params.alpha = .8f;
        params.setTitle("YaJarvis");
        try {
            windows.addView(pill, params);
        } catch (
            WindowManager.BadTokenException | WindowManager.InvalidDisplayException | SecurityException ex) {
            hide();
            return;
        }
        windowParams = params;
        pill.setAlpha(0f);
        pill.setTranslationY(-dp(8));
        pill.animate()
            .alpha(1f)
            .translationY(0)
            .setDuration(220)
            .setInterpolator(new DecelerateInterpolator())
            .start();
    }

    private void startWave() {
        if (animation != null || !ValueAnimator.areAnimatorsEnabled())
            return;
        animation = ValueAnimator.ofFloat(0f, (float) (Math.PI * 2));
        animation.setDuration(1250);
        animation.setRepeatCount(ValueAnimator.INFINITE);
        animation.setInterpolator(new LinearInterpolator());
        Wave animatedWave = wave;
        animation.addUpdateListener(value -> {
            animatedWave.angle = (float) value.getAnimatedValue();
            animatedWave.invalidate();
        });
        animation.start();
    }

    private void stopWave() {
        if (animation == null)
            return;
        animation.cancel();
        animation = null;
    }

    private int dp(float value) {
        return Math.round(value * context.getResources().getDisplayMetrics().density);
    }

    private final class Wave extends View {
        private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private int color;
        private float angle;

        Wave() {
            super(context);
        }

        @Override
        protected void onDraw(Canvas canvas) {
            super.onDraw(canvas);
            paint.setColor(color);
            float barWidth = dp(3);
            float spacing = dp(6);
            float middle = getHeight() / 2f;
            for (int bar = 0; bar < 5; bar++) {
                float x = getWidth() / 2f + (bar - 2) * spacing;
                float height = dp(5) + dp(11) * (1f + (float) Math.sin(angle + bar * .83)) * .5f;
                canvas.drawRoundRect(x - barWidth / 2, middle - height / 2, x + barWidth / 2,
                    middle + height / 2, barWidth / 2, barWidth / 2, paint);
            }
        }
    }
}
