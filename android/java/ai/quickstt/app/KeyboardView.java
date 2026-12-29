package ai.quickstt.app;

import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.RectF;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.HapticFeedbackConstants;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.inputmethod.EditorInfo;
import android.widget.LinearLayout;
import android.widget.PopupWindow;
import android.widget.TextView;

import java.util.ArrayList;
import java.util.List;

/**
 * Full-featured Gboard-style keyboard canvas view.
 *
 * <p>Supports:
 * <ul>
 *   <li>Multi-language layouts (QWERTY, ES+Ñ, AZERTY, QWERTZ, Greek, Arabic RTL, Hindi)</li>
 *   <li>Optional top number row, Symbols page 1 (?123) and 2 (=\&lt;), and Phone/Number Numpad</li>
 *   <li>Shift (single tap) + Caps Lock (double tap) with vector arrow states</li>
 *   <li>Floating key-press preview popup + long-press accent/alternate picker with drag-to-select</li>
 *   <li>Multi-touch rollover (fast two-thumb typing commits previous key cleanly)</li>
 *   <li>Spacebar horizontal drag cursor scrubbing + double-tap period</li>
 *   <li>Backspace hold auto-repeat (accelerating) + swipe-left word delete</li>
 *   <li>Glide/gesture typing with smooth fading trail ribbon</li>
 *   <li>Context-aware email (@ / .com) and URL (/ / .com) keys + dynamic EditorInfo action icon</li>
 *   <li>One-handed left/right rail with flip &amp; expand buttons</li>
 * </ul>
 */
public final class KeyboardView extends View {

    public interface Listener {
        void onText(String text);
        void onBackspace();
        void onBackspaceWord();
        void onEnter();
        void onShiftToggle(boolean lock);
        void onModeSwitch(int mode); // 0=alpha, 1=sym1, 2=sym2, 3=emoji
        void onGlobeTap();
        void onGlobeLongPress();
        void onCursorMove(int deltaChars);
        void onGlideWord(String word);
        void onOneHandedChange(String side); // "off", "left", "right"
        void onSpaceTap();
        void onSpaceLongPress();
        void onFeedback(boolean keySound);
    }

    public static final int MODE_ALPHA = 0;
    public static final int MODE_SYM1 = 1;
    public static final int MODE_SYM2 = 2;
    public static final int MODE_NUMPAD = 3;

    private static final int TYPE_CHAR = 0;
    private static final int TYPE_SHIFT = 1;
    private static final int TYPE_BACKSPACE = 2;
    private static final int TYPE_MODE = 3;
    private static final int TYPE_SPACE = 4;
    private static final int TYPE_ENTER = 5;
    private static final int TYPE_GLOBE = 6;
    private static final int TYPE_EMOJI = 7;

    private static final class KeySpec {
        final int type;
        final String code;
        final String label;
        final String hint;
        final int modeTarget;
        final RectF hit = new RectF();
        final RectF draw = new RectF();
        final boolean isFn;
        final boolean isAccent;

        KeySpec(int type, String code, String label, String hint, int modeTarget,
                boolean isFn, boolean isAccent) {
            this.type = type;
            this.code = code;
            this.label = label;
            this.hint = hint;
            this.modeTarget = modeTarget;
            this.isFn = isFn;
            this.isAccent = isAccent;
        }
    }

    private static final class TrailPoint {
        final float x;
        final float y;
        final long timeMs;

        TrailPoint(float x, float y, long timeMs) {
            this.x = x;
            this.y = y;
            this.timeMs = timeMs;
        }
    }

    private final Handler handler = new Handler(Looper.getMainLooper());
    private final Listener listener;

    private KeyboardTheme theme = KeyboardTheme.GBOARD_DARK;
    private String lang = "en";
    private String modelShort = "Whistle";
    private int mode = MODE_ALPHA;
    private boolean shifted = false;
    private boolean capsLock = false;
    private boolean numberRow = true;
    private boolean showLangKey = true;
    private boolean haptics = true;
    private boolean sound = false;
    private boolean glideEnabled = true;
    private String heightMode = "normal"; // compact, normal, tall
    private String oneHanded = "off"; // off, left, right
    private int imeAction = EditorInfo.IME_ACTION_NONE;
    private boolean emailField = false;
    private boolean urlField = false;

    private final List<KeySpec> keys = new ArrayList<>();
    private final RectF railExpandRect = new RectF();
    private final RectF railFlipRect = new RectF();

    // Paints
    private final Paint keyPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint shadowPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint borderPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint textPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint subPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint iconPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint iconFillPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint trailPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Path iconPath = new Path();
    private final Path trailPath = new Path();

    // Active pointer tracking
    private int activePointerId = -1;
    private KeySpec activeKey = null;
    private float downX, downY, lastX;
    private boolean longPressTriggered = false;
    private boolean spaceScrubbing = false;
    private float spaceScrubAccum = 0f;
    private boolean backspaceSwiping = false;
    private float backspaceSwipeAccum = 0f;
    private boolean glideActive = false;
    private final StringBuilder glideSeq = new StringBuilder();
    private final List<TrailPoint> trail = new ArrayList<>();
    private long lastShiftTapMs = 0L;
    private int repeatCount = 0;

    // Popups
    private PopupWindow previewPopup;
    private TextView previewText;
    private PopupWindow altPopup;
    private LinearLayout altContainer;
    private String[] currentAlts;
    private int selectedAltIndex = 0;
    private float altAnchorLeft;
    private float altCellWidth;

    private final Runnable longPressRunnable = new Runnable() {
        @Override
        public void run() {
            if (activeKey == null) {
                return;
            }
            if (activeKey.type == TYPE_BACKSPACE) {
                longPressTriggered = true;
                repeatCount = 0;
                handler.post(repeatBackspaceRunnable);
                return;
            }
            if (activeKey.type == TYPE_SPACE) {
                longPressTriggered = true;
                dismissPreview();
                if (haptics) performHapticFeedback(HapticFeedbackConstants.LONG_PRESS);
                listener.onSpaceLongPress();
                return;
            }
            if (activeKey.type == TYPE_GLOBE) {
                longPressTriggered = true;
                dismissPreview();
                if (haptics) performHapticFeedback(HapticFeedbackConstants.LONG_PRESS);
                listener.onGlobeLongPress();
                return;
            }
            if (activeKey.type == TYPE_CHAR && !glideActive) {
                boolean upper = (shifted || capsLock) && mode == MODE_ALPHA;
                String[] alts = KeyboardLayouts.longPressAlternates(
                        activeKey.code, lang, upper, mode == MODE_ALPHA && !numberRow);
                if (alts != null && alts.length > 0) {
                    longPressTriggered = true;
                    dismissPreview();
                    if (haptics) performHapticFeedback(HapticFeedbackConstants.LONG_PRESS);
                    showAltPopup(activeKey, alts);
                }
            }
        }
    };

    private final Runnable repeatBackspaceRunnable = new Runnable() {
        @Override
        public void run() {
            if (activeKey == null || activeKey.type != TYPE_BACKSPACE || backspaceSwiping) {
                return;
            }
            repeatCount++;
            if (repeatCount > 12) {
                listener.onBackspaceWord();
            } else {
                listener.onBackspace();
            }
            if (haptics && repeatCount % 2 == 0) {
                performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK);
            }
            long delay = repeatCount > 10 ? 55L : (repeatCount > 4 ? 75L : 110L);
            handler.postDelayed(this, delay);
        }
    };

    private final Runnable fadeTrailRunnable = new Runnable() {
        @Override
        public void run() {
            long now = System.currentTimeMillis();
            boolean changed = false;
            for (int i = trail.size() - 1; i >= 0; i--) {
                if (now - trail.get(i).timeMs > 260L) {
                    trail.remove(i);
                    changed = true;
                }
            }
            if (changed || !trail.isEmpty()) {
                invalidate();
            }
            if (!trail.isEmpty()) {
                handler.postDelayed(this, 16L);
            }
        }
    };

    public KeyboardView(Context context, Listener listener) {
        super(context);
        this.listener = listener;
        setWillNotDraw(false);
        setClickable(true);
        setFocusable(false);

        keyPaint.setStyle(Paint.Style.FILL);
        shadowPaint.setStyle(Paint.Style.FILL);
        borderPaint.setStyle(Paint.Style.STROKE);
        borderPaint.setStrokeWidth(dp(0.8f));

        textPaint.setTextAlign(Paint.Align.CENTER);
        textPaint.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));

        subPaint.setTextAlign(Paint.Align.RIGHT);
        subPaint.setTypeface(Typeface.create("sans-serif", Typeface.NORMAL));

        iconPaint.setStyle(Paint.Style.STROKE);
        iconPaint.setStrokeCap(Paint.Cap.ROUND);
        iconPaint.setStrokeJoin(Paint.Join.ROUND);

        iconFillPaint.setStyle(Paint.Style.FILL);

        trailPaint.setStyle(Paint.Style.STROKE);
        trailPaint.setStrokeCap(Paint.Cap.ROUND);
        trailPaint.setStrokeJoin(Paint.Join.ROUND);
        trailPaint.setStrokeWidth(dp(6f));
    }

    public void configure(
            KeyboardTheme theme,
            String lang,
            String modelShort,
            int mode,
            boolean shifted,
            boolean capsLock,
            boolean numberRow,
            boolean showLangKey,
            boolean haptics,
            boolean sound,
            boolean glideEnabled,
            String heightMode,
            String oneHanded,
            int imeAction,
            boolean emailField,
            boolean urlField) {
        boolean sizeChanged = !this.heightMode.equals(heightMode)
                || this.numberRow != numberRow
                || this.mode != mode
                || !this.lang.equals(lang);
        this.theme = theme != null ? theme : KeyboardTheme.GBOARD_DARK;
        this.lang = lang != null ? lang : "en";
        this.modelShort = modelShort != null ? modelShort : "";
        this.mode = mode;
        this.shifted = shifted;
        this.capsLock = capsLock;
        this.numberRow = numberRow;
        this.showLangKey = showLangKey;
        this.haptics = haptics;
        this.sound = sound;
        this.glideEnabled = glideEnabled;
        this.heightMode = heightMode != null ? heightMode : "normal";
        this.oneHanded = oneHanded != null ? oneHanded : "off";
        this.imeAction = imeAction;
        this.emailField = emailField;
        this.urlField = urlField;
        setBackgroundColor(this.theme.bg);
        if (sizeChanged) {
            requestLayout();
        }
        rebuildKeys(getWidth(), getHeight());
        invalidate();
    }

    public void setShiftState(boolean shifted, boolean capsLock) {
        this.shifted = shifted;
        this.capsLock = capsLock;
        rebuildKeys(getWidth(), getHeight());
        invalidate();
    }

    public int desiredHeightPx() {
        float rowDp;
        if ("compact".equals(heightMode)) rowDp = 46f;
        else if ("tall".equals(heightMode)) rowDp = 58f;
        else rowDp = 52f;

        if (mode == MODE_NUMPAD) {
            return dp(rowDp * 4f + 22f);
        }
        int alphaRows = (mode == MODE_ALPHA) ? KeyboardLayouts.alphaRows(lang).length : 3;
        float numDp = (mode == MODE_ALPHA && numberRow) ? (rowDp * 0.78f) : 0f;
        float total = numDp + (alphaRows + 1) * rowDp + 18f;
        return dp(total);
    }

    @Override
    protected void onMeasure(int widthMeasureSpec, int heightMeasureSpec) {
        int w = MeasureSpec.getSize(widthMeasureSpec);
        setMeasuredDimension(w, desiredHeightPx());
    }

    @Override
    protected void onSizeChanged(int w, int h, int oldw, int oldh) {
        super.onSizeChanged(w, h, oldw, oldh);
        rebuildKeys(w, h);
    }

    private void rebuildKeys(int viewW, int viewH) {
        keys.clear();
        railExpandRect.setEmpty();
        railFlipRect.setEmpty();
        if (viewW <= 0 || viewH <= 0) {
            return;
        }

        float padSide = dp(3f);
        float padTop = dp(5f);
        float padBottom = dp(7f);
        float kbLeft = padSide;
        float kbRight = viewW - padSide;

        // One-handed mode shrinks width to ~82% and places flip/expand rail on opposite edge
        if (!"off".equals(oneHanded) && mode != MODE_NUMPAD) {
            float railW = viewW * 0.16f;
            float cy = viewH * 0.5f;
            float btnS = dp(42f);
            if ("left".equals(oneHanded)) {
                kbRight = viewW - railW - padSide;
                float rcx = viewW - railW * 0.5f;
                railExpandRect.set(rcx - btnS * 0.5f, cy - btnS - dp(8f), rcx + btnS * 0.5f, cy - dp(8f));
                railFlipRect.set(rcx - btnS * 0.5f, cy + dp(8f), rcx + btnS * 0.5f, cy + btnS + dp(8f));
            } else {
                kbLeft = railW + padSide;
                float rcx = railW * 0.5f;
                railExpandRect.set(rcx - btnS * 0.5f, cy - btnS - dp(8f), rcx + btnS * 0.5f, cy - dp(8f));
                railFlipRect.set(rcx - btnS * 0.5f, cy + dp(8f), rcx + btnS * 0.5f, cy + btnS + dp(8f));
            }
        }

        float kbW = kbRight - kbLeft;
        float kbH = viewH - padTop - padBottom;
        float gapX = dp(4.5f);
        float gapY = dp(6.5f);

        if (mode == MODE_NUMPAD) {
            float rowH = kbH / 4f;
            for (int r = 0; r < 4; r++) {
                String[] row = KeyboardLayouts.NUMPAD[r];
                float y0 = padTop + r * rowH;
                float y1 = y0 + rowH;
                float colW = kbW / 4f;
                for (int c = 0; c < row.length; c++) {
                    String ch = row[c];
                    float x0 = kbLeft + c * colW;
                    float x1 = x0 + colW;
                    KeySpec k = new KeySpec(TYPE_CHAR, ch, ch, null, -1, c == 3, false);
                    k.hit.set(x0, y0, x1, y1);
                    k.draw.set(x0 + gapX * 0.6f, y0 + gapY * 0.45f, x1 - gapX * 0.6f, y1 - gapY * 0.45f);
                    keys.add(k);
                }
            }
            // Add dedicated Backspace + Enter on bottom-right override column if wanted?
            // Replace last column row 2/3 with Backspace and Enter for authentic phone numpad!
            KeySpec delKey = null;
            KeySpec entKey = null;
            for (int i = keys.size() - 1; i >= 0; i--) {
                KeySpec ks = keys.get(i);
                if (Math.abs(ks.hit.left - (kbLeft + 3 * kbW / 4f)) < 2f) {
                    if (Math.abs(ks.hit.top - (padTop + 2 * rowH)) < 2f) {
                        delKey = ks;
                    } else if (Math.abs(ks.hit.top - (padTop + 3 * rowH)) < 2f) {
                        entKey = ks;
                    }
                }
            }
            if (delKey != null) {
                keys.remove(delKey);
                KeySpec bs = new KeySpec(TYPE_BACKSPACE, "", "⌫", null, -1, true, false);
                bs.hit.set(delKey.hit);
                bs.draw.set(delKey.draw);
                keys.add(bs);
            }
            if (entKey != null) {
                keys.remove(entKey);
                KeySpec en = new KeySpec(TYPE_ENTER, "", "↵", null, -1, false, true);
                en.hit.set(entKey.hit);
                en.draw.set(entKey.draw);
                keys.add(en);
            }
            return;
        }

        boolean showNum = (mode == MODE_ALPHA && numberRow);
        String[][] rows = (mode == MODE_ALPHA)
                ? KeyboardLayouts.alphaRows(lang)
                : (mode == MODE_SYM1 ? KeyboardLayouts.SYMBOLS_1 : KeyboardLayouts.SYMBOLS_2);

        float numRatio = showNum ? 0.78f : 0f;
        float totalWeight = numRatio + rows.length + 1.0f;
        float unitH = kbH / totalWeight;
        float curY = padTop;

        // Optional top number row
        if (showNum) {
            float rowH = unitH * numRatio;
            float colW = kbW / KeyboardLayouts.NUMBER_ROW.length;
            for (int i = 0; i < KeyboardLayouts.NUMBER_ROW.length; i++) {
                String d = KeyboardLayouts.NUMBER_ROW[i];
                float x0 = kbLeft + i * colW;
                KeySpec k = new KeySpec(TYPE_CHAR, d, d, null, -1, false, false);
                k.hit.set(x0, curY, x0 + colW, curY + rowH);
                k.draw.set(x0 + gapX * 0.45f, curY + gapY * 0.3f, x0 + colW - gapX * 0.45f, curY + rowH - gapY * 0.3f);
                keys.add(k);
            }
            curY += rowH;
        }

        boolean upper = (shifted || capsLock) && mode == MODE_ALPHA;
        boolean alphaSpecialLast = (mode == MODE_ALPHA && rows.length == 4); // Hindi 4-row

        for (int r = 0; r < rows.length; r++) {
            String[] row = rows[r];
            float rowH = unitH;
            boolean isLastLetterRow = (r == rows.length - 1);

            if (!isLastLetterRow) {
                float sidePad = 0f;
                if (mode == MODE_ALPHA && r == 1 && row.length == 9 && !"ar".equals(lang) && !"el".equals(lang)) {
                    sidePad = kbW * 0.048f; // Classic Gboard indent on ASDFGHJKL row
                } else if (mode == MODE_ALPHA && r == 0 && "el".equals(lang)) {
                    sidePad = kbW * 0.04f;
                }
                float rowLeft = kbLeft + sidePad;
                float rowW = kbW - sidePad * 2f;
                float colW = rowW / row.length;
                for (int c = 0; c < row.length; c++) {
                    String raw = row[c];
                    String label = (mode == MODE_ALPHA) ? KeyboardLayouts.applyCase(raw, lang, upper) : raw;
                    String hint = (mode == MODE_ALPHA && r == 0)
                            ? KeyboardLayouts.topHint(raw, lang, numberRow)
                            : null;
                    float x0 = rowLeft + c * colW;
                    float hitLeft = (c == 0) ? kbLeft : x0;
                    float hitRight = (c == row.length - 1) ? kbRight : (x0 + colW);
                    KeySpec k = new KeySpec(TYPE_CHAR, raw, label, hint, -1, false, false);
                    k.hit.set(hitLeft, curY, hitRight, curY + rowH);
                    k.draw.set(x0 + gapX * 0.5f, curY + gapY * 0.48f, x0 + colW - gapX * 0.5f, curY + rowH - gapY * 0.48f);
                    keys.add(k);
                }
            } else {
                // Bottom letter row with Shift (or =\< / ?123) on left and Backspace on right
                float fnW = alphaSpecialLast ? kbW * 0.115f : kbW * 0.145f;
                float innerLeft = kbLeft + fnW;
                float innerRight = kbRight - fnW;
                float innerW = innerRight - innerLeft;

                if (mode == MODE_ALPHA) {
                    KeySpec shift = new KeySpec(TYPE_SHIFT, "", "⇧", null, -1, true, false);
                    shift.hit.set(kbLeft, curY, innerLeft, curY + rowH);
                    shift.draw.set(kbLeft + gapX * 0.5f, curY + gapY * 0.48f, innerLeft - gapX * 0.5f, curY + rowH - gapY * 0.48f);
                    keys.add(shift);
                } else {
                    String symLabel = (mode == MODE_SYM1) ? "=\\<" : "?123";
                    int nextSym = (mode == MODE_SYM1) ? MODE_SYM2 : MODE_SYM1;
                    KeySpec symSwitch = new KeySpec(TYPE_MODE, "", symLabel, null, nextSym, true, false);
                    symSwitch.hit.set(kbLeft, curY, innerLeft, curY + rowH);
                    symSwitch.draw.set(kbLeft + gapX * 0.5f, curY + gapY * 0.48f, innerLeft - gapX * 0.5f, curY + rowH - gapY * 0.48f);
                    keys.add(symSwitch);
                }

                float colW = innerW / row.length;
                for (int c = 0; c < row.length; c++) {
                    String raw = row[c];
                    String label = (mode == MODE_ALPHA) ? KeyboardLayouts.applyCase(raw, lang, upper) : raw;
                    float x0 = innerLeft + c * colW;
                    KeySpec k = new KeySpec(TYPE_CHAR, raw, label, null, -1, false, false);
                    k.hit.set(x0, curY, x0 + colW, curY + rowH);
                    k.draw.set(x0 + gapX * 0.5f, curY + gapY * 0.48f, x0 + colW - gapX * 0.5f, curY + rowH - gapY * 0.48f);
                    keys.add(k);
                }

                KeySpec bs = new KeySpec(TYPE_BACKSPACE, "", "⌫", null, -1, true, false);
                bs.hit.set(innerRight, curY, kbRight, curY + rowH);
                bs.draw.set(innerRight + gapX * 0.5f, curY + gapY * 0.48f, kbRight - gapX * 0.5f, curY + rowH - gapY * 0.48f);
                keys.add(bs);
            }
            curY += rowH;
        }

        // Bottom control row: [?123/ABC] [, / @ / /] [🌐] [Spacebar] [. / .com] [Enter]
        float rowH = unitH;
        float x = kbLeft;
        float modeW = kbW * 0.145f;
        String modeLabel = (mode == MODE_ALPHA) ? "?123" : "ABC";
        int modeTarget = (mode == MODE_ALPHA) ? MODE_SYM1 : MODE_ALPHA;
        KeySpec modeKey = new KeySpec(TYPE_MODE, "", modeLabel, null, modeTarget, true, false);
        modeKey.hit.set(x, curY, x + modeW, curY + rowH);
        modeKey.draw.set(x + gapX * 0.5f, curY + gapY * 0.48f, x + modeW - gapX * 0.5f, curY + rowH - gapY * 0.48f);
        keys.add(modeKey);
        x += modeW;

        // Context-aware left punctuation key
        float commaW = kbW * 0.095f;
        String leftCh = emailField ? "@" : (urlField ? "/" : KeyboardLayouts.commaKey(lang));
        KeySpec commaKey = new KeySpec(TYPE_CHAR, leftCh, leftCh, null, -1, true, false);
        commaKey.hit.set(x, curY, x + commaW, curY + rowH);
        commaKey.draw.set(x + gapX * 0.5f, curY + gapY * 0.48f, x + commaW - gapX * 0.5f, curY + rowH - gapY * 0.48f);
        keys.add(commaKey);
        x += commaW;

        // Optional Globe / Language switcher
        if (showLangKey) {
            float globeW = kbW * 0.095f;
            KeySpec globeKey = new KeySpec(TYPE_GLOBE, "", "🌐", null, -1, true, false);
            globeKey.hit.set(x, curY, x + globeW, curY + rowH);
            globeKey.draw.set(x + gapX * 0.5f, curY + gapY * 0.48f, x + globeW - gapX * 0.5f, curY + rowH - gapY * 0.48f);
            keys.add(globeKey);
            x += globeW;
        }

        // Right side: optional .com chip (email/url) + period + Enter
        float enterW = kbW * 0.16f;
        float periodW = kbW * 0.095f;
        float dotComW = (emailField || urlField) ? kbW * 0.115f : 0f;
        float spaceRight = kbRight - enterW - periodW - dotComW;

        String spaceLabel = KeyboardLayouts.spacebarLabel(lang, modelShort);
        KeySpec spaceKey = new KeySpec(TYPE_SPACE, " ", spaceLabel, null, -1, false, false);
        spaceKey.hit.set(x, curY, spaceRight, curY + rowH);
        spaceKey.draw.set(x + gapX * 0.5f, curY + gapY * 0.48f, spaceRight - gapX * 0.5f, curY + rowH - gapY * 0.48f);
        keys.add(spaceKey);
        x = spaceRight;

        if (dotComW > 0f) {
            KeySpec dcKey = new KeySpec(TYPE_CHAR, ".com", ".com", null, -1, true, false);
            dcKey.hit.set(x, curY, x + dotComW, curY + rowH);
            dcKey.draw.set(x + gapX * 0.5f, curY + gapY * 0.48f, x + dotComW - gapX * 0.5f, curY + rowH - gapY * 0.48f);
            keys.add(dcKey);
            x += dotComW;
        }

        String periodCh = KeyboardLayouts.periodKey(lang);
        KeySpec periodKey = new KeySpec(TYPE_CHAR, periodCh, periodCh, null, -1, true, false);
        periodKey.hit.set(x, curY, x + periodW, curY + rowH);
        periodKey.draw.set(x + gapX * 0.5f, curY + gapY * 0.48f, x + periodW - gapX * 0.5f, curY + rowH - gapY * 0.48f);
        keys.add(periodKey);
        x += periodW;

        KeySpec enterKey = new KeySpec(TYPE_ENTER, "", "↵", null, -1, false, true);
        enterKey.hit.set(x, curY, kbRight, curY + rowH);
        enterKey.draw.set(x + gapX * 0.5f, curY + gapY * 0.48f, kbRight - gapX * 0.5f, curY + rowH - gapY * 0.48f);
        keys.add(enterKey);
    }

    @Override
    protected void onDraw(Canvas canvas) {
        super.onDraw(canvas);
        float w = getWidth();
        float h = getHeight();
        if (w <= 0 || h <= 0) {
            return;
        }

        canvas.drawColor(theme.bg);

        float keyRadius = dp(8.5f);
        float shadowOffset = dp(1.4f);

        for (KeySpec k : keys) {
            boolean pressed = (k == activeKey) && !glideActive;
            float r = (k.type == TYPE_ENTER || k.type == TYPE_SPACE) ? Math.min(dp(18f), k.draw.height() * 0.48f) : keyRadius;

            // Shadow (authentic Gboard key lift)
            shadowPaint.setColor(theme.keyShadow);
            RectF sr = new RectF(k.draw.left, k.draw.top + shadowOffset, k.draw.right, k.draw.bottom + shadowOffset);
            canvas.drawRoundRect(sr, r, r, shadowPaint);

            // Key fill
            int fill;
            if (k.isAccent) {
                fill = pressed ? theme.accentPressed : theme.accent;
            } else if (k.type == TYPE_SPACE) {
                fill = pressed ? theme.keyPressedBg : theme.spacebarBg;
            } else if (k.type == TYPE_SHIFT && (shifted || capsLock)) {
                fill = theme.accentSoft;
            } else if (k.isFn) {
                fill = pressed ? theme.fnKeyPressedBg : theme.fnKeyBg;
            } else {
                fill = pressed ? theme.keyPressedBg : theme.keyBg;
            }
            keyPaint.setColor(fill);
            canvas.drawRoundRect(k.draw, r, r, keyPaint);

            if (Color.alpha(theme.keyBorder) > 0 && !k.isAccent) {
                borderPaint.setColor(theme.keyBorder);
                canvas.drawRoundRect(k.draw, r, r, borderPaint);
            }

            // Content
            float cx = k.draw.centerX();
            float cy = k.draw.centerY();

            if (k.type == TYPE_SHIFT) {
                drawShiftIcon(canvas, cx, cy, (shifted || capsLock) ? theme.accent : theme.keyText, shifted || capsLock, capsLock);
            } else if (k.type == TYPE_BACKSPACE) {
                drawBackspaceIcon(canvas, cx, cy, theme.keyText);
            } else if (k.type == TYPE_ENTER) {
                drawEnterIcon(canvas, cx, cy, theme.accentText);
            } else if (k.type == TYPE_GLOBE) {
                drawGlobeIcon(canvas, cx, cy, theme.keyText);
            } else if (k.type == TYPE_SPACE) {
                textPaint.setColor(spaceScrubbing ? theme.accent : theme.keySubText);
                textPaint.setTextSize(sp(11.5f));
                Paint.FontMetrics fm = textPaint.getFontMetrics();
                String txt = spaceScrubbing ? "‹  Move cursor  ›" : k.label;
                canvas.drawText(txt, cx, cy - (fm.ascent + fm.descent) * 0.5f, textPaint);
            } else {
                boolean smallText = k.label.length() > 1;
                textPaint.setColor(k.isAccent ? theme.accentText : theme.keyText);
                textPaint.setTextSize(mode == MODE_NUMPAD ? sp(22f) : (smallText ? sp(13.5f) : (k.hint != null || !numberRow ? sp(21f) : sp(19.5f))));
                Paint.FontMetrics fm = textPaint.getFontMetrics();
                float yOffset = k.hint != null ? dp(1.5f) : 0f;
                canvas.drawText(k.label, cx, cy - (fm.ascent + fm.descent) * 0.5f + yOffset, textPaint);

                if (k.hint != null) {
                    subPaint.setColor(theme.keySubText);
                    subPaint.setTextSize(sp(9.5f));
                    canvas.drawText(k.hint, k.draw.right - dp(4.5f), k.draw.top + dp(11.5f), subPaint);
                }
            }
        }

        // One-handed rail buttons
        if (!railExpandRect.isEmpty()) {
            drawRailButton(canvas, railExpandRect, true);
            drawRailButton(canvas, railFlipRect, false);
        }

        // Glide typing smooth ribbon
        if (trail.size() >= 2) {
            long now = System.currentTimeMillis();
            for (int i = 1; i < trail.size(); i++) {
                TrailPoint a = trail.get(i - 1);
                TrailPoint b = trail.get(i);
                float age = (now - b.timeMs) / 260f;
                int alpha = Math.max(0, Math.min(220, Math.round((1f - age) * 220f)));
                trailPaint.setColor((alpha << 24) | (theme.glideTrail & 0x00FFFFFF));
                trailPaint.setStrokeWidth(dp(2.5f + (1f - age) * 5.0f));
                canvas.drawLine(a.x, a.y, b.x, b.y, trailPaint);
            }
        }
    }

    private void drawRailButton(Canvas canvas, RectF r, boolean expand) {
        keyPaint.setColor(theme.fnKeyBg);
        canvas.drawRoundRect(r, dp(21f), dp(21f), keyPaint);
        iconPaint.setColor(theme.toolbarIcon);
        iconPaint.setStrokeWidth(dp(2.0f));
        float cx = r.centerX();
        float cy = r.centerY();
        float d = dp(6.5f);
        iconPath.reset();
        if (expand) {
            iconPath.moveTo(cx - d, cy);
            iconPath.lineTo(cx + d, cy);
            iconPath.moveTo(cx - d * 0.4f, cy - d * 0.65f);
            iconPath.lineTo(cx - d, cy);
            iconPath.lineTo(cx - d * 0.4f, cy + d * 0.65f);
            iconPath.moveTo(cx + d * 0.4f, cy - d * 0.65f);
            iconPath.lineTo(cx + d, cy);
            iconPath.lineTo(cx + d * 0.4f, cy + d * 0.65f);
        } else {
            boolean left = "left".equals(oneHanded);
            float dir = left ? 1f : -1f;
            iconPath.moveTo(cx - dir * d * 0.4f, cy - d * 0.7f);
            iconPath.lineTo(cx + dir * d * 0.45f, cy);
            iconPath.lineTo(cx - dir * d * 0.4f, cy + d * 0.7f);
        }
        canvas.drawPath(iconPath, iconPaint);
    }

    private void drawShiftIcon(Canvas canvas, float cx, float cy, int color, boolean filled, boolean locked) {
        float hw = dp(9.5f);
        float stemW = dp(4.0f);
        float topY = cy - dp(8.5f);
        float midY = cy + dp(0.5f);
        float botY = cy + dp(7.0f) - (locked ? dp(1.5f) : 0f);
        iconPath.reset();
        iconPath.moveTo(cx, topY);
        iconPath.lineTo(cx + hw, midY);
        iconPath.lineTo(cx + stemW, midY);
        iconPath.lineTo(cx + stemW, botY);
        iconPath.lineTo(cx - stemW, botY);
        iconPath.lineTo(cx - stemW, midY);
        iconPath.lineTo(cx - hw, midY);
        iconPath.close();
        if (filled) {
            iconFillPaint.setColor(color);
            canvas.drawPath(iconPath, iconFillPaint);
        } else {
            iconPaint.setColor(color);
            iconPaint.setStrokeWidth(dp(1.9f));
            canvas.drawPath(iconPath, iconPaint);
        }
        if (locked) {
            iconPaint.setColor(color);
            iconPaint.setStrokeWidth(dp(2.1f));
            canvas.drawLine(cx - stemW - dp(2.5f), botY + dp(4.0f), cx + stemW + dp(2.5f), botY + dp(4.0f), iconPaint);
        }
    }

    private void drawBackspaceIcon(Canvas canvas, float cx, float cy, int color) {
        iconPaint.setColor(color);
        iconPaint.setStrokeWidth(dp(1.85f));
        float l = cx - dp(10.5f);
        float r = cx + dp(10.5f);
        float t = cy - dp(7.0f);
        float b = cy + dp(7.0f);
        iconPath.reset();
        iconPath.moveTo(l, cy);
        iconPath.lineTo(l + dp(5.5f), t);
        iconPath.lineTo(r, t);
        iconPath.lineTo(r, b);
        iconPath.lineTo(l + dp(5.5f), b);
        iconPath.close();
        canvas.drawPath(iconPath, iconPaint);
        float xcx = cx + dp(2.2f);
        float xd = dp(3.1f);
        canvas.drawLine(xcx - xd, cy - xd, xcx + xd, cy + xd, iconPaint);
        canvas.drawLine(xcx + xd, cy - xd, xcx - xd, cy + xd, iconPaint);
    }

    private void drawEnterIcon(Canvas canvas, float cx, float cy, int color) {
        iconPaint.setColor(color);
        iconPaint.setStrokeWidth(dp(2.2f));
        iconPath.reset();
        if (imeAction == EditorInfo.IME_ACTION_SEARCH) {
            float rad = dp(6.0f);
            canvas.drawCircle(cx - dp(2f), cy - dp(2f), rad, iconPaint);
            canvas.drawLine(cx + dp(2.5f), cy + dp(2.5f), cx + dp(7.5f), cy + dp(7.5f), iconPaint);
        } else if (imeAction == EditorInfo.IME_ACTION_SEND) {
            iconFillPaint.setColor(color);
            iconPath.moveTo(cx - dp(8.5f), cy - dp(7.5f));
            iconPath.lineTo(cx + dp(9.5f), cy);
            iconPath.lineTo(cx - dp(8.5f), cy + dp(7.5f));
            iconPath.lineTo(cx - dp(4.8f), cy);
            iconPath.close();
            canvas.drawPath(iconPath, iconFillPaint);
        } else if (imeAction == EditorInfo.IME_ACTION_DONE) {
            iconPath.moveTo(cx - dp(7.5f), cy + dp(0.5f));
            iconPath.lineTo(cx - dp(2.0f), cy + dp(6.0f));
            iconPath.lineTo(cx + dp(8.0f), cy - dp(5.5f));
            canvas.drawPath(iconPath, iconPaint);
        } else if (imeAction == EditorInfo.IME_ACTION_GO || imeAction == EditorInfo.IME_ACTION_NEXT) {
            iconPath.moveTo(cx - dp(8f), cy);
            iconPath.lineTo(cx + dp(7.5f), cy);
            iconPath.moveTo(cx + dp(1.5f), cy - dp(6f));
            iconPath.lineTo(cx + dp(7.5f), cy);
            iconPath.lineTo(cx + dp(1.5f), cy + dp(6f));
            canvas.drawPath(iconPath, iconPaint);
        } else {
            // Classic return arrow
            iconPath.moveTo(cx + dp(7.5f), cy - dp(5.5f));
            iconPath.lineTo(cx + dp(7.5f), cy + dp(2.5f));
            iconPath.lineTo(cx - dp(7.0f), cy + dp(2.5f));
            iconPath.moveTo(cx - dp(2.5f), cy - dp(2.0f));
            iconPath.lineTo(cx - dp(7.5f), cy + dp(2.5f));
            iconPath.lineTo(cx - dp(2.5f), cy + dp(7.0f));
            canvas.drawPath(iconPath, iconPaint);
        }
    }

    private void drawGlobeIcon(Canvas canvas, float cx, float cy, int color) {
        iconPaint.setColor(color);
        iconPaint.setStrokeWidth(dp(1.55f));
        float r = dp(8.2f);
        canvas.drawCircle(cx, cy, r, iconPaint);
        RectF oval = new RectF(cx - r * 0.46f, cy - r, cx + r * 0.46f, cy + r);
        canvas.drawOval(oval, iconPaint);
        canvas.drawLine(cx - r, cy, cx + r, cy, iconPaint);
    }

    private KeySpec findKey(float x, float y) {
        for (int i = keys.size() - 1; i >= 0; i--) {
            KeySpec k = keys.get(i);
            if (k.hit.contains(x, y)) {
                return k;
            }
        }
        return null;
    }

    @Override
    public boolean onTouchEvent(MotionEvent event) {
        int action = event.getActionMasked();
        int idx = event.getActionIndex();
        int pid = event.getPointerId(idx);

        switch (action) {
            case MotionEvent.ACTION_DOWN:
                float x0 = event.getX(idx);
                float y0 = event.getY(idx);
                if (!railExpandRect.isEmpty() && railExpandRect.contains(x0, y0)) {
                    tapFeedback();
                    listener.onOneHandedChange("off");
                    return true;
                }
                if (!railFlipRect.isEmpty() && railFlipRect.contains(x0, y0)) {
                    tapFeedback();
                    listener.onOneHandedChange("left".equals(oneHanded) ? "right" : "left");
                    return true;
                }
                beginKeyTouch(pid, x0, y0);
                return true;

            case MotionEvent.ACTION_POINTER_DOWN:
                // Multi-touch rollover: commit the previous finger's key immediately!
                if (activeKey != null && !longPressTriggered && !spaceScrubbing && !backspaceSwiping && !glideActive) {
                    commitKey(activeKey);
                }
                clearActiveTouch();
                beginKeyTouch(pid, event.getX(idx), event.getY(idx));
                return true;

            case MotionEvent.ACTION_MOVE: {
                int pIdx = event.findPointerIndex(activePointerId);
                if (pIdx < 0) return true;
                float x = event.getX(pIdx);
                float y = event.getY(pIdx);
                float dx = x - downX;
                float dy = y - downY;

                // Drag selection inside long-press alternate popup
                if (longPressTriggered && altPopup != null && altPopup.isShowing() && currentAlts != null) {
                    int col = Math.max(0, Math.min(currentAlts.length - 1,
                            (int) ((event.getRawX() - altAnchorLeft) / Math.max(1f, altCellWidth))));
                    if (col != selectedAltIndex) {
                        selectedAltIndex = col;
                        highlightAltCell(selectedAltIndex);
                    }
                    return true;
                }

                // Spacebar cursor scrubbing
                if (activeKey != null && activeKey.type == TYPE_SPACE) {
                    if (!spaceScrubbing && Math.abs(dx) > dp(12f)) {
                        spaceScrubbing = true;
                        handler.removeCallbacks(longPressRunnable);
                        spaceScrubAccum = 0f;
                        invalidate();
                    }
                    if (spaceScrubbing) {
                        spaceScrubAccum += (x - lastX);
                        float step = dp(11f);
                        int move = (int) (spaceScrubAccum / step);
                        if (move != 0) {
                            spaceScrubAccum -= move * step;
                            listener.onCursorMove(move);
                            if (haptics) performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK);
                        }
                    }
                    lastX = x;
                    return true;
                }

                // Backspace swipe-left word delete
                if (activeKey != null && activeKey.type == TYPE_BACKSPACE) {
                    if (!backspaceSwiping && dx < -dp(18f)) {
                        backspaceSwiping = true;
                        handler.removeCallbacks(longPressRunnable);
                        handler.removeCallbacks(repeatBackspaceRunnable);
                        backspaceSwipeAccum = 0f;
                    }
                    if (backspaceSwiping) {
                        backspaceSwipeAccum += (x - lastX);
                        float step = dp(24f);
                        if (backspaceSwipeAccum <= -step) {
                            backspaceSwipeAccum += step;
                            listener.onBackspaceWord();
                            if (haptics) performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK);
                        }
                    }
                    lastX = x;
                    return true;
                }

                // Glide typing across letter keys
                if (glideEnabled && mode == MODE_ALPHA && KeyboardLayouts.supportsLatinSuggestions(lang)
                        && activeKey != null && activeKey.type == TYPE_CHAR && activeKey.code.length() == 1
                        && Character.isLetter(activeKey.code.charAt(0)) && !longPressTriggered) {
                    float dist = (float) Math.hypot(dx, dy);
                    if (!glideActive && dist > dp(22f)) {
                        KeySpec over = findKey(x, y);
                        if (over != null && over != activeKey && over.type == TYPE_CHAR) {
                            glideActive = true;
                            handler.removeCallbacks(longPressRunnable);
                            dismissPreview();
                            glideSeq.setLength(0);
                            glideSeq.append(activeKey.code);
                            trail.clear();
                            trail.add(new TrailPoint(downX, downY, System.currentTimeMillis()));
                        }
                    }
                    if (glideActive) {
                        trail.add(new TrailPoint(x, y, System.currentTimeMillis()));
                        while (trail.size() > 40) trail.remove(0);
                        KeySpec over = findKey(x, y);
                        if (over != null && over.type == TYPE_CHAR && over.code.length() == 1
                                && Character.isLetter(over.code.charAt(0))) {
                            if (glideSeq.length() == 0 || glideSeq.charAt(glideSeq.length() - 1) != over.code.charAt(0)) {
                                glideSeq.append(over.code);
                            }
                        }
                        invalidate();
                        handler.removeCallbacks(fadeTrailRunnable);
                        handler.postDelayed(fadeTrailRunnable, 16L);
                        lastX = x;
                        return true;
                    }
                }

                lastX = x;
                return true;
            }

            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_POINTER_UP: {
                if (pid != activePointerId) {
                    return true;
                }
                if (longPressTriggered && altPopup != null && altPopup.isShowing() && currentAlts != null) {
                    String pick = currentAlts[Math.max(0, Math.min(currentAlts.length - 1, selectedAltIndex))];
                    listener.onText(pick);
                    clearActiveTouch();
                    return true;
                }
                if (glideActive) {
                    String word = SuggestionEngine.matchGlide(getContext(), glideSeq.toString(), shifted || capsLock);
                    if (word != null) {
                        listener.onGlideWord(word);
                    }
                    glideActive = false;
                    glideSeq.setLength(0);
                    clearActiveTouch();
                    handler.removeCallbacks(fadeTrailRunnable);
                    handler.postDelayed(fadeTrailRunnable, 16L);
                    return true;
                }
                if (activeKey != null && !longPressTriggered && !spaceScrubbing && !backspaceSwiping) {
                    commitKey(activeKey);
                }
                clearActiveTouch();
                return true;
            }

            case MotionEvent.ACTION_CANCEL:
                clearActiveTouch();
                return true;

            default:
                return super.onTouchEvent(event);
        }
    }

    private void beginKeyTouch(int pid, float x, float y) {
        activePointerId = pid;
        activeKey = findKey(x, y);
        downX = x;
        downY = y;
        lastX = x;
        longPressTriggered = false;
        spaceScrubbing = false;
        backspaceSwiping = false;
        glideActive = false;
        if (activeKey != null) {
            tapFeedback();
            if (activeKey.type == TYPE_CHAR && activeKey.label.length() <= 4 && mode != MODE_NUMPAD) {
                showPreview(activeKey);
            }
            if (activeKey.type == TYPE_CHAR || activeKey.type == TYPE_BACKSPACE
                    || activeKey.type == TYPE_SPACE || activeKey.type == TYPE_GLOBE) {
                handler.postDelayed(longPressRunnable, activeKey.type == TYPE_BACKSPACE ? 360L : 320L);
            }
            invalidate();
        }
    }

    private void commitKey(KeySpec k) {
        switch (k.type) {
            case TYPE_CHAR:
                listener.onText(k.label);
                break;
            case TYPE_SHIFT: {
                long now = System.currentTimeMillis();
                boolean doubleTap = (now - lastShiftTapMs) < 330L;
                lastShiftTapMs = now;
                listener.onShiftToggle(doubleTap);
                break;
            }
            case TYPE_BACKSPACE:
                listener.onBackspace();
                break;
            case TYPE_MODE:
                listener.onModeSwitch(k.modeTarget);
                break;
            case TYPE_SPACE:
                listener.onSpaceTap();
                break;
            case TYPE_ENTER:
                listener.onEnter();
                break;
            case TYPE_GLOBE:
                listener.onGlobeTap();
                break;
            case TYPE_EMOJI:
                listener.onModeSwitch(3);
                break;
            default:
                break;
        }
    }

    private void clearActiveTouch() {
        handler.removeCallbacks(longPressRunnable);
        handler.removeCallbacks(repeatBackspaceRunnable);
        dismissPreview();
        dismissAltPopup();
        activePointerId = -1;
        activeKey = null;
        longPressTriggered = false;
        spaceScrubbing = false;
        backspaceSwiping = false;
        invalidate();
    }

    private void tapFeedback() {
        if (haptics) {
            performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP);
        }
        listener.onFeedback(sound);
    }

    private void showPreview(KeySpec k) {
        try {
            if (previewText == null) {
                previewText = new TextView(getContext());
                previewText.setGravity(Gravity.CENTER);
                previewText.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
                previewText.setTextSize(TypedValue.COMPLEX_UNIT_SP, 26f);
                previewPopup = new PopupWindow(previewText,
                        ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, false);
                previewPopup.setTouchable(false);
                previewPopup.setClippingEnabled(false);
            }
            GradientDrawable bg = new GradientDrawable();
            bg.setColor(theme.popupBg);
            bg.setCornerRadius(dp(12f));
            bg.setStroke(dp(1f), theme.popupBorder);
            previewText.setBackground(bg);
            previewText.setTextColor(theme.keyText);
            previewText.setText(k.label);

            int pw = Math.max(dp(48f), Math.round(k.draw.width() * 1.28f));
            int ph = dp(56f);
            previewPopup.setWidth(pw);
            previewPopup.setHeight(ph);
            int[] loc = new int[2];
            getLocationInWindow(loc);
            int x = loc[0] + Math.round(k.draw.centerX() - pw * 0.5f);
            int y = loc[1] + Math.round(k.draw.top - ph - dp(4f));
            if (previewPopup.isShowing()) {
                previewPopup.update(x, y, pw, ph);
            } else {
                previewPopup.showAtLocation(this, Gravity.NO_GRAVITY, x, y);
            }
        } catch (Throwable ignored) {
        }
    }

    private void dismissPreview() {
        try {
            if (previewPopup != null && previewPopup.isShowing()) {
                previewPopup.dismiss();
            }
        } catch (Throwable ignored) {
        }
    }

    private void showAltPopup(KeySpec k, String[] alts) {
        try {
            dismissAltPopup();
            currentAlts = alts;
            selectedAltIndex = 0;

            altContainer = new LinearLayout(getContext());
            altContainer.setOrientation(LinearLayout.HORIZONTAL);
            int pad = dp(4f);
            altContainer.setPadding(pad, pad, pad, pad);
            GradientDrawable bg = new GradientDrawable();
            bg.setColor(theme.popupBg);
            bg.setCornerRadius(dp(14f));
            bg.setStroke(dp(1f), theme.popupBorder);
            altContainer.setBackground(bg);
            if (Build.VERSION.SDK_INT >= 21) {
                altContainer.setElevation(dp(8f));
            }

            int maxCols = Math.min(alts.length, 8);
            int cellW = dp(38f);
            int cellH = dp(44f);
            int totalW = cellW * maxCols + pad * 2;
            if (alts.length > maxCols) {
                cellW = Math.max(dp(31f), (getWidth() - dp(24f)) / alts.length);
                totalW = cellW * alts.length + pad * 2;
            }
            altCellWidth = cellW;

            for (int i = 0; i < alts.length; i++) {
                TextView tv = new TextView(getContext());
                tv.setText(alts[i]);
                tv.setGravity(Gravity.CENTER);
                tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 20f);
                tv.setTextColor(theme.keyText);
                altContainer.addView(tv, new LinearLayout.LayoutParams(cellW, cellH));
            }
            highlightAltCell(0);

            altPopup = new PopupWindow(altContainer, totalW, cellH + pad * 2, false);
            altPopup.setTouchable(false);
            altPopup.setClippingEnabled(false);

            int[] loc = new int[2];
            getLocationInWindow(loc);
            int x = loc[0] + Math.round(k.draw.centerX() - totalW * 0.5f);
            x = Math.max(dp(6f), Math.min(getWidth() - totalW - dp(6f), x));
            int y = loc[1] + Math.round(k.draw.top - cellH - pad * 2 - dp(6f));
            altAnchorLeft = x + pad;
            altPopup.showAtLocation(this, Gravity.NO_GRAVITY, x, y);
        } catch (Throwable ignored) {
        }
    }

    private void highlightAltCell(int idx) {
        if (altContainer == null) {
            return;
        }
        for (int i = 0; i < altContainer.getChildCount(); i++) {
            TextView tv = (TextView) altContainer.getChildAt(i);
            if (i == idx) {
                GradientDrawable sel = new GradientDrawable();
                sel.setColor(theme.accent);
                sel.setCornerRadius(dp(9f));
                tv.setBackground(sel);
                tv.setTextColor(theme.accentText);
            } else {
                tv.setBackground(null);
                tv.setTextColor(theme.keyText);
            }
        }
    }

    private void dismissAltPopup() {
        try {
            if (altPopup != null && altPopup.isShowing()) {
                altPopup.dismiss();
            }
        } catch (Throwable ignored) {
        }
        currentAlts = null;
        altContainer = null;
    }

    @Override
    protected void onDetachedFromWindow() {
        handler.removeCallbacksAndMessages(null);
        dismissPreview();
        dismissAltPopup();
        super.onDetachedFromWindow();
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
