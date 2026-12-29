package ai.quickstt.app;

import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.RectF;
import android.graphics.Typeface;
import android.util.TypedValue;
import android.view.Choreographer;
import android.view.MotionEvent;
import android.view.View;

/**
 * Full Gboard-style inline Voice Dictation panel rendered inside the keyboard area.
 *
 * <p>Features smooth 60/120fps {@link Choreographer} animations:
 * <ul>
 *   <li>Pulsing mic halo orb reacting 1:1 to real AAudio microphone RMS level</li>
 *   <li>Indeterminate circular loading arc during model onload / transcribe / offload</li>
 *   <li>17-bar rolling real-time audio waveform visualizer with soft outer glow</li>
 *   <li>Live partial transcript preview &amp; elapsed timer</li>
 *   <li>Interactive pills: Model Switcher, Language Picker, Clean/Verbatim Style toggle (Cohere 2.0)</li>
 *   <li>Bottom controls: Back-to-Keyboard, Cancel (✕), Space, Backspace (⌫), Enter (↵)</li>
 * </ul>
 */
public final class VoicePanelView extends View implements Choreographer.FrameCallback {

    public interface Listener {
        void onMicToggle();
        void onCancelTurn();
        void onBackToKeys();
        void onOpenModels();
        void onOpenLanguages();
        void onToggleStyle();
        void onBackspace();
        void onSpace();
        void onEnter();
    }

    private static final int BAR_COUNT = 17;

    private final Listener listener;
    private KeyboardTheme theme = KeyboardTheme.GBOARD_DARK;

    private String statusLabel = "Tap mic to speak";
    private String partialText = "";
    private String modelName = "Cactus Whistle 16M";
    private String modelShort = "Whistle";
    private String langBadge = "EN";
    private String style = "clean";
    private boolean supportsStyle = false;
    private boolean recording = false;
    private boolean busy = false;
    private boolean errorState = false;
    private boolean modelLoaded = false;
    private float targetLevel = 0f;
    private float smoothLevel = 0f;
    private long recordingStartMs = 0L;

    private final float[] history = new float[BAR_COUNT];
    private int historyHead = 0;

    private float spinnerAngle = 0f;
    private float pulsePhase = 0f;
    private long lastFrameNanos = 0L;
    private boolean animating = false;

    private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint strokePaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint textPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint subTextPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Path path = new Path();
    private final RectF rect = new RectF();

    // Hit rectangles
    private final RectF closeRect = new RectF();
    private final RectF modelChipRect = new RectF();
    private final RectF langChipRect = new RectF();
    private final RectF styleChipRect = new RectF();
    private final RectF micOrbRect = new RectF();
    private final RectF cancelBtnRect = new RectF();
    private final RectF keysBtnRect = new RectF();
    private final RectF spaceBtnRect = new RectF();
    private final RectF delBtnRect = new RectF();
    private final RectF enterBtnRect = new RectF();

    public VoicePanelView(Context context, Listener listener) {
        super(context);
        this.listener = listener;
        for (int i = 0; i < BAR_COUNT; i++) {
            history[i] = 0.06f;
        }
        strokePaint.setStyle(Paint.Style.STROKE);
        strokePaint.setStrokeCap(Paint.Cap.ROUND);
        strokePaint.setStrokeJoin(Paint.Join.ROUND);

        textPaint.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        textPaint.setTextAlign(Paint.Align.CENTER);
        subTextPaint.setTypeface(Typeface.create("sans-serif", Typeface.NORMAL));
        subTextPaint.setTextAlign(Paint.Align.CENTER);
    }

    public void setTheme(KeyboardTheme theme) {
        this.theme = theme != null ? theme : KeyboardTheme.GBOARD_DARK;
        invalidate();
    }

    public void setMeta(String modelName, String modelShort, String langBadge,
                        String style, boolean supportsStyle, boolean modelLoaded) {
        this.modelName = modelName != null ? modelName : "QuickSTT";
        this.modelShort = modelShort != null ? modelShort : "STT";
        this.langBadge = langBadge != null ? langBadge : "EN";
        this.style = style != null ? style : "clean";
        this.supportsStyle = supportsStyle;
        this.modelLoaded = modelLoaded;
        invalidate();
    }

    public void updateState(String status, boolean isRecording, boolean isBusy,
                            float level, String partial, boolean isError) {
        if (isRecording && !this.recording) {
            recordingStartMs = System.currentTimeMillis();
        }
        if (status != null && !status.isEmpty()) {
            this.statusLabel = status;
        }
        this.recording = isRecording;
        this.busy = isBusy;
        this.errorState = isError;
        this.targetLevel = Math.max(0f, Math.min(1f, level));
        if (partial != null) {
            this.partialText = partial;
        } else if (!isRecording && !isBusy && !isError) {
            this.partialText = "";
        }
        if (isRecording) {
            history[historyHead] = 0.08f + Math.min(1f, this.targetLevel * 1.4f);
            historyHead = (historyHead + 1) % BAR_COUNT;
        }
        invalidate();
    }

    public void startAnimation() {
        if (!animating) {
            animating = true;
            lastFrameNanos = System.nanoTime();
            Choreographer.getInstance().postFrameCallback(this);
        }
    }

    public void stopAnimation() {
        animating = false;
        Choreographer.getInstance().removeFrameCallback(this);
    }

    @Override
    protected void onAttachedToWindow() {
        super.onAttachedToWindow();
        startAnimation();
    }

    @Override
    protected void onDetachedFromWindow() {
        stopAnimation();
        super.onDetachedFromWindow();
    }

    @Override
    protected void onMeasure(int widthMeasureSpec, int heightMeasureSpec) {
        int w = MeasureSpec.getSize(widthMeasureSpec);
        setMeasuredDimension(w, dp(248f));
    }

    @Override
    public void doFrame(long frameTimeNanos) {
        if (!animating) return;
        float dt = (frameTimeNanos - lastFrameNanos) * 1e-9f;
        if (dt <= 0f || dt > 0.1f) dt = 0.016f;
        lastFrameNanos = frameTimeNanos;

        spinnerAngle = (spinnerAngle + dt * 340f) % 360f;
        pulsePhase = (pulsePhase + dt * (recording ? 3.2f : 1.5f)) % (float) (Math.PI * 2.0);
        float goal = recording ? Math.max(0.12f, targetLevel * 1.6f) : (busy ? 0.35f : 0.06f);
        float k = goal > smoothLevel ? 18f : 7f;
        smoothLevel += (goal - smoothLevel) * Math.min(1f, dt * k);

        if (getVisibility() == VISIBLE) {
            invalidate();
        }
        Choreographer.getInstance().postFrameCallback(this);
    }

    @Override
    protected void onDraw(Canvas canvas) {
        super.onDraw(canvas);
        float w = getWidth();
        float h = getHeight();
        if (w <= 0 || h <= 0) return;

        canvas.drawColor(theme.bg);

        // ── Top Header Row: [← Keys] [Model Chip] [Lang Chip] [Clean/Verbatim] ──
        float topY = dp(10f);
        float chipH = dp(32f);
        float chipR = dp(16f);

        // Left close/back button
        closeRect.set(dp(10f), topY, dp(42f), topY + chipH);
        paint.setColor(theme.chipBg);
        canvas.drawRoundRect(closeRect, chipR, chipR, paint);
        strokePaint.setColor(theme.toolbarIcon);
        strokePaint.setStrokeWidth(dp(2f));
        float ccx = closeRect.centerX();
        float ccy = closeRect.centerY();
        canvas.drawLine(ccx + dp(4f), ccy - dp(5f), ccx - dp(2.5f), ccy, strokePaint);
        canvas.drawLine(ccx - dp(2.5f), ccy, ccx + dp(4f), ccy + dp(5f), strokePaint);

        // Right language pill
        float langW = dp(52f);
        langChipRect.set(w - dp(10f) - langW, topY, w - dp(10f), topY + chipH);
        paint.setColor(theme.chipBg);
        canvas.drawRoundRect(langChipRect, chipR, chipR, paint);
        textPaint.setColor(theme.keyText);
        textPaint.setTextSize(sp(11.5f));
        drawCenteredText(canvas, langBadge, langChipRect.centerX(), langChipRect.centerY(), textPaint);

        // Optional Cohere 2.0 Clean / Verbatim toggle chip
        float modelRight = langChipRect.left - dp(6f);
        if (supportsStyle) {
            float styleW = dp(78f);
            styleChipRect.set(modelRight - styleW, topY, modelRight, topY + chipH);
            boolean isClean = "clean".equalsIgnoreCase(style);
            paint.setColor(isClean ? theme.chipActiveBg : theme.chipBg);
            canvas.drawRoundRect(styleChipRect, chipR, chipR, paint);
            textPaint.setColor(isClean ? theme.chipActiveText : theme.keySubText);
            textPaint.setTextSize(sp(11f));
            drawCenteredText(canvas, isClean ? "Clean ▾" : "Verbatim ▾", styleChipRect.centerX(), styleChipRect.centerY(), textPaint);
            modelRight = styleChipRect.left - dp(6f);
        } else {
            styleChipRect.setEmpty();
        }

        // Active Model pill
        float modelLeft = closeRect.right + dp(6f);
        modelChipRect.set(modelLeft, topY, Math.max(modelLeft + dp(80f), modelRight), topY + chipH);
        paint.setColor(theme.chipBg);
        canvas.drawRoundRect(modelChipRect, chipR, chipR, paint);
        // Status dot
        float dotX = modelChipRect.left + dp(13f);
        float dotY = modelChipRect.centerY();
        paint.setColor(busy ? theme.accent : (modelLoaded ? theme.success : theme.keySubText));
        canvas.drawCircle(dotX, dotY, dp(3.5f), paint);
        textPaint.setColor(theme.keyText);
        textPaint.setTextSize(sp(11.5f));
        String chipLabel = modelShort + " ▾";
        drawCenteredText(canvas, chipLabel, (dotX + dp(6f) + modelChipRect.right - dp(6f)) * 0.5f, modelChipRect.centerY(), textPaint);

        // ── Middle Stage: Status / Waveform / Pulsing Mic Orb / Spinner ───────
        float stageTop = topY + chipH + dp(8f);
        float statusY = stageTop + dp(14f);

        String headline = statusLabel;
        if (recording && recordingStartMs > 0L) {
            long secs = (System.currentTimeMillis() - recordingStartMs) / 1000L;
            headline = String.format("%s · %d:%02d", "Listening", secs / 60, secs % 60);
        }
        textPaint.setColor(errorState ? theme.danger : (recording ? theme.accent : theme.keyText));
        textPaint.setTextSize(sp(13.5f));
        canvas.drawText(headline, w * 0.5f, statusY, textPaint);

        // Live partial text preview line (clipped)
        if (!partialText.isEmpty()) {
            subTextPaint.setColor(errorState ? theme.danger : theme.keySubText);
            subTextPaint.setTextSize(sp(11.5f));
            String show = partialText.length() > 54 ? "…" + partialText.substring(partialText.length() - 52) : partialText;
            canvas.drawText(show, w * 0.5f, statusY + dp(17f), subTextPaint);
        }

        // Center Mic Orb + flanking RMS waveform bars
        float orbCy = h * 0.54f;
        float orbCx = w * 0.5f;
        float orbR = dp(33f);
        micOrbRect.set(orbCx - orbR, orbCy - orbR, orbCx + orbR, orbCy + orbR);

        // Flanking live waveform bars
        float barW = dp(3.0f);
        float barGap = dp(4.5f);
        int sideBars = 7;
        float maxBarH = dp(42f);
        for (int i = 0; i < sideBars; i++) {
            int histIdxL = (historyHead + i) % BAR_COUNT;
            int histIdxR = (historyHead + (BAR_COUNT - 1 - i)) % BAR_COUNT;
            float normL = recording ? history[histIdxL] : (busy ? 0.16f + 0.12f * (float) Math.abs(Math.sin(pulsePhase + i * 0.6f)) : 0.08f);
            float normR = recording ? history[histIdxR] : (busy ? 0.16f + 0.12f * (float) Math.abs(Math.sin(pulsePhase + i * 0.6f + 1.0f)) : 0.08f);
            float falloff = 0.45f + 0.55f * ((float) (i + 1) / sideBars);
            float hL = Math.max(dp(4f), Math.min(maxBarH, normL * maxBarH * falloff));
            float hR = Math.max(dp(4f), Math.min(maxBarH, normR * maxBarH * falloff));
            float lx = orbCx - orbR - dp(16f) - (sideBars - 1 - i) * (barW + barGap);
            float rx = orbCx + orbR + dp(16f) + i * (barW + barGap);

            paint.setColor(recording ? theme.accent : (busy ? theme.accentSoft : theme.divider));
            rect.set(lx - barW, orbCy - hL * 0.5f, lx, orbCy + hL * 0.5f);
            canvas.drawRoundRect(rect, barW * 0.5f, barW * 0.5f, paint);

            rect.set(rx, orbCy - hR * 0.5f, rx + barW, orbCy + hR * 0.5f);
            canvas.drawRoundRect(rect, barW * 0.5f, barW * 0.5f, paint);
        }

        // Animated halo ring behind the orb
        if (recording) {
            float haloR = orbR + dp(5f) + (float) Math.sin(pulsePhase) * dp(4f) + smoothLevel * dp(12f);
            paint.setColor((0x30 << 24) | (theme.danger & 0x00FFFFFF));
            canvas.drawCircle(orbCx, orbCy, haloR, paint);
        } else if (busy) {
            float haloR = orbR + dp(8f);
            strokePaint.setColor(theme.divider);
            strokePaint.setStrokeWidth(dp(3.0f));
            canvas.drawCircle(orbCx, orbCy, haloR, strokePaint);
            strokePaint.setColor(theme.accent);
            rect.set(orbCx - haloR, orbCy - haloR, orbCx + haloR, orbCy + haloR);
            canvas.drawArc(rect, spinnerAngle, 120f, false, strokePaint);
        }

        // Main orb surface
        paint.setColor(recording ? theme.danger : (busy ? theme.fnKeyBg : theme.accent));
        canvas.drawCircle(orbCx, orbCy, orbR, paint);

        // Inside orb glyph
        if (busy) {
            float sr = dp(12f);
            strokePaint.setColor(theme.divider);
            strokePaint.setStrokeWidth(dp(2.6f));
            canvas.drawCircle(orbCx, orbCy, sr, strokePaint);
            strokePaint.setColor(theme.accent);
            rect.set(orbCx - sr, orbCy - sr, orbCx + sr, orbCy + sr);
            canvas.drawArc(rect, -spinnerAngle * 1.15f, 220f, false, strokePaint);
        } else if (recording) {
            // Crisp stop square
            paint.setColor(0xFFFFFFFF);
            float sq = dp(10f);
            rect.set(orbCx - sq, orbCy - sq, orbCx + sq, orbCy + sq);
            canvas.drawRoundRect(rect, dp(3f), dp(3f), paint);
        } else {
            drawMicGlyph(canvas, orbCx, orbCy, theme.accentText);
        }

        // Sub-hint below orb
        subTextPaint.setColor(theme.keySubText);
        subTextPaint.setTextSize(sp(11f));
        String bottomHint = recording
                ? "Tap to stop & insert"
                : (busy ? "Running locally on device…" : (errorState ? "Tap mic to retry" : "On-device · " + modelName));
        canvas.drawText(bottomHint, w * 0.5f, orbCy + orbR + dp(20f), subTextPaint);

        // ── Bottom Control Bar: [✕ Cancel] [⌨ Keys] [Space] [⌫] [↵] ──────────
        float barH = dp(44f);
        float barBottom = h - dp(10f);
        float barTop = barBottom - barH;
        float gap = dp(6f);
        float padX = dp(10f);

        float keysW = dp(52f);
        float cancelW = dp(48f);
        float delW = dp(48f);
        float enterW = dp(54f);
        float x = padX;

        keysBtnRect.set(x, barTop, x + keysW, barBottom);
        paint.setColor(theme.fnKeyBg);
        canvas.drawRoundRect(keysBtnRect, dp(12f), dp(12f), paint);
        textPaint.setColor(theme.keyText);
        textPaint.setTextSize(sp(12.5f));
        drawCenteredText(canvas, "ABC", keysBtnRect.centerX(), keysBtnRect.centerY(), textPaint);
        x += keysW + gap;

        cancelBtnRect.set(x, barTop, x + cancelW, barBottom);
        paint.setColor((recording || busy) ? theme.dangerSoft : theme.fnKeyBg);
        canvas.drawRoundRect(cancelBtnRect, dp(12f), dp(12f), paint);
        textPaint.setColor((recording || busy) ? theme.danger : theme.keySubText);
        textPaint.setTextSize(sp(15f));
        drawCenteredText(canvas, "✕", cancelBtnRect.centerX(), cancelBtnRect.centerY(), textPaint);
        x += cancelW + gap;

        float spaceRight = w - padX - enterW - gap - delW - gap;
        spaceBtnRect.set(x, barTop, Math.max(x + dp(40f), spaceRight), barBottom);
        paint.setColor(theme.spacebarBg);
        canvas.drawRoundRect(spaceBtnRect, dp(16f), dp(16f), paint);
        textPaint.setColor(theme.keySubText);
        textPaint.setTextSize(sp(11.5f));
        drawCenteredText(canvas, "space", spaceBtnRect.centerX(), spaceBtnRect.centerY(), textPaint);

        delBtnRect.set(spaceBtnRect.right + gap, barTop, spaceBtnRect.right + gap + delW, barBottom);
        paint.setColor(theme.fnKeyBg);
        canvas.drawRoundRect(delBtnRect, dp(12f), dp(12f), paint);
        textPaint.setColor(theme.keyText);
        textPaint.setTextSize(sp(16f));
        drawCenteredText(canvas, "⌫", delBtnRect.centerX(), delBtnRect.centerY(), textPaint);

        enterBtnRect.set(delBtnRect.right + gap, barTop, w - padX, barBottom);
        paint.setColor(theme.accent);
        canvas.drawRoundRect(enterBtnRect, dp(16f), dp(16f), paint);
        textPaint.setColor(theme.accentText);
        textPaint.setTextSize(sp(16f));
        drawCenteredText(canvas, "↵", enterBtnRect.centerX(), enterBtnRect.centerY(), textPaint);
    }

    private void drawMicGlyph(Canvas canvas, float cx, float cy, int color) {
        paint.setColor(color);
        rect.set(cx - dp(5.2f), cy - dp(11.5f), cx + dp(5.2f), cy + dp(2.0f));
        canvas.drawRoundRect(rect, dp(5.2f), dp(5.2f), paint);
        strokePaint.setColor(color);
        strokePaint.setStrokeWidth(dp(2.3f));
        rect.set(cx - dp(9.5f), cy - dp(7.5f), cx + dp(9.5f), cy + dp(7.0f));
        canvas.drawArc(rect, 0f, 180f, false, strokePaint);
        canvas.drawLine(cx, cy + dp(7.0f), cx, cy + dp(12.0f), strokePaint);
        canvas.drawLine(cx - dp(5.0f), cy + dp(12.0f), cx + dp(5.0f), cy + dp(12.0f), strokePaint);
    }

    private void drawCenteredText(Canvas canvas, String text, float cx, float cy, Paint p) {
        Paint.FontMetrics fm = p.getFontMetrics();
        canvas.drawText(text, cx, cy - (fm.ascent + fm.descent) * 0.5f, p);
    }

    @Override
    public boolean onTouchEvent(MotionEvent event) {
        if (event.getActionMasked() != MotionEvent.ACTION_UP) {
            return true;
        }
        float x = event.getX();
        float y = event.getY();
        if (micOrbRect.contains(x, y)) {
            listener.onMicToggle();
        } else if (closeRect.contains(x, y) || keysBtnRect.contains(x, y)) {
            listener.onBackToKeys();
        } else if (cancelBtnRect.contains(x, y)) {
            listener.onCancelTurn();
        } else if (modelChipRect.contains(x, y)) {
            listener.onOpenModels();
        } else if (langChipRect.contains(x, y)) {
            listener.onOpenLanguages();
        } else if (!styleChipRect.isEmpty() && styleChipRect.contains(x, y)) {
            listener.onToggleStyle();
        } else if (delBtnRect.contains(x, y)) {
            listener.onBackspace();
        } else if (spaceBtnRect.contains(x, y)) {
            listener.onSpace();
        } else if (enterBtnRect.contains(x, y)) {
            listener.onEnter();
        }
        return true;
    }

    private int dp(float v) {
        return Math.round(TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP, v, getResources().getDisplayMetrics()));
    }

    private float sp(float v) {
        return TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_SP, v, getResources().getDisplayMetrics());
    }
}
