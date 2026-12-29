package ai.quickstt.app;

import android.content.Context;
import android.content.Intent;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.inputmethodservice.InputMethodService;
import android.media.AudioManager;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;
import android.text.InputType;
import android.text.TextUtils;
import android.util.Log;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.View;
import android.view.WindowInsets;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodInfo;
import android.view.inputmethod.InputMethodManager;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;

import org.json.JSONObject;

import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * Full-featured Gboard-like Android Keyboard ({@link InputMethodService}) with
 * built-in local Speech-to-Text (Cohere Transcribe 2.0 Nano &amp; 2B, Cactus Whistle,
 * Whisper, Moonshine, SenseVoice, Canary, Parakeet, Nemotron, Qwen3-ASR) and
 * optional Cloud APIs.
 *
 * <p>Uses {@code android.permission.BIND_INPUT_METHOD} — Android's official API
 * for keyboards and voice typing.
 */
public final class QuickSttInputMethodService extends InputMethodService {

    private static final String TAG = "QuickSTT";

    private static final int PANEL_KEYS = 0;
    private static final int PANEL_VOICE = 1;
    private static final int PANEL_EMOJI = 2;
    private static final int PANEL_CLIPBOARD = 3;
    private static final int PANEL_MODELS = 4;
    private static final int PANEL_MENU = 5;
    private static final int PANEL_LANG = 6;

    // Native Rust hooks (registered by Overlay.initNative / lib.rs)
    private static native String nativeGetCatalogJson();
    private static native String nativeGetSettingsJson();
    private static native void nativeSelectModel(int index);
    private static native void nativeSelectApiModel(String provider, String model);
    private static native void nativeSetLanguage(String code);
    private static native void nativeSetStyle(String style);
    private static native void nativeDownloadModel(int index);
    private static native void nativeCancelDownload();
    private static native void nativeUnloadModel();
    private static native void nativeSaveSetting(String key, String value);

    private static volatile QuickSttInputMethodService instance;
    private static volatile boolean awaitingPickerOnResume = false;
    private static volatile EditorInfo lastEditorInfo;

    private static boolean turnStartedComposing = false;
    private static boolean turnNeedsLeadingSpace = false;

    private static volatile boolean liveRecording = false;
    private static volatile boolean liveBusy = false;
    private static volatile float liveLevel = 0.0f;
    private static volatile String liveStateLabel = "Ready";
    private static volatile String livePartial = "";
    private static volatile boolean liveError = false;

    private final Handler main = new Handler(Looper.getMainLooper());

    // Views
    private LinearLayout rootLayout;
    private FrameLayout stripContainer;
    private LinearLayout toolbarRow;
    private LinearLayout suggestionRow;
    private FrameLayout panelHost;
    private View navInsetSpacer;

    private TextView menuBtn, emojiBtn, clipBtn, modelChip, langChip, settingsBtn, micBtn;
    private TextView suggestBackBtn;
    private final TextView[] suggestSlots = new TextView[3];
    private TextView incognitoBadge;

    private KeyboardView keyboardView;
    private VoicePanelView voicePanel;
    private EmojiPanelView emojiPanel;
    private ClipboardPanelView clipboardPanel;
    private ModelSheetView modelSheet;
    private QuickMenuView quickMenu;
    private LanguagePickerView languagePicker;

    // State synced with Rust settings.json
    private KeyboardTheme theme = KeyboardTheme.GBOARD_DARK;
    private String lang = "en";
    private String transcriptStyle = "clean";
    private String lastCatalogRaw = "";
    private String activeModelName = "Cactus Whistle 16M";
    private String activeModelShort = "Whistle";
    private boolean activeModelLoaded = false;
    private boolean activeSupportsStyle = false;
    private String heightMode = "normal";
    private String oneHanded = "off";
    private boolean numberRow = true;
    private boolean haptics = true;
    private boolean keySound = false;
    private boolean autoCaps = true;
    private boolean doubleSpacePeriod = true;
    private boolean glideTyping = true;
    private boolean suggestionsEnabled = true;

    private int activePanel = PANEL_KEYS;
    private int kbMode = KeyboardView.MODE_ALPHA;
    private boolean shifted = false;
    private boolean capsLock = false;
    private boolean sensitiveField = false;
    private int imeAction = EditorInfo.IME_ACTION_NONE;
    private boolean emailField = false;
    private boolean urlField = false;
    private long lastSpaceTapMs = 0L;
    private String currentWord = "";

    @Override
    public void onCreate() {
        super.onCreate();
        instance = this;
        Overlay.initNative(this);
        ClipboardStore.attach(this);
        SuggestionEngine.ensureLoaded(this);
        Bubble.ensureWatcher(this);
        loadSettingsFromNative();
        loadCatalogFromNative();
        Log.i(TAG, "QuickSttInputMethodService (full Gboard-like IME) created");
    }

    @Override
    public boolean onEvaluateFullscreenMode() {
        return false;
    }

    @Override
    public boolean onEvaluateInputViewShown() {
        super.onEvaluateInputViewShown();
        EditorInfo info = getCurrentInputEditorInfo();
        if (info == null) {
            info = lastEditorInfo;
        }
        return isEditableEditor(info);
    }

    @Override
    public View onCreateInputView() {
        rootLayout = new LinearLayout(this);
        rootLayout.setOrientation(LinearLayout.VERTICAL);

        // Top 44dp Gboard Toolbar / Suggestion strip
        stripContainer = new FrameLayout(this);
        buildToolbarRow();
        buildSuggestionRow();
        stripContainer.addView(toolbarRow, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        stripContainer.addView(suggestionRow, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        rootLayout.addView(stripContainer, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, dp(44)));

        // Main panel host
        panelHost = new FrameLayout(this);
        buildPanels();
        rootLayout.addView(panelHost, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT));

        // Navigation bar inset spacer (prevents keys colliding with gesture bar)
        navInsetSpacer = new View(this);
        rootLayout.addView(navInsetSpacer, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, 0));

        if (Build.VERSION.SDK_INT >= 20) {
            rootLayout.setOnApplyWindowInsetsListener(new View.OnApplyWindowInsetsListener() {
                @Override
                public WindowInsets onApplyWindowInsets(View v, WindowInsets insets) {
                    int bottom = 0;
                    if (Build.VERSION.SDK_INT >= 30) {
                        bottom = insets.getInsets(WindowInsets.Type.navigationBars()).bottom;
                    } else {
                        bottom = insets.getSystemWindowInsetBottom();
                    }
                    // On some OEMs IME window already excludes nav bar; cap defensively
                    if (bottom > dp(56)) bottom = 0;
                    navInsetSpacer.getLayoutParams().height = bottom;
                    navInsetSpacer.requestLayout();
                    return insets;
                }
            });
        }

        applyThemeToAll();
        showPanel(PANEL_KEYS);
        refreshAutoCaps();
        return rootLayout;
    }

    private void buildToolbarRow() {
        toolbarRow = new LinearLayout(this);
        toolbarRow.setOrientation(LinearLayout.HORIZONTAL);
        toolbarRow.setGravity(Gravity.CENTER_VERTICAL);
        toolbarRow.setPadding(dp(6), dp(4), dp(6), dp(4));

        menuBtn = makeToolbarIcon("⊞", new View.OnClickListener() {
            @Override public void onClick(View v) { showPanel(activePanel == PANEL_MENU ? PANEL_KEYS : PANEL_MENU); }
        });
        toolbarRow.addView(menuBtn, new LinearLayout.LayoutParams(dp(38), dp(36)));

        emojiBtn = makeToolbarIcon("☺", new View.OnClickListener() {
            @Override public void onClick(View v) { showPanel(activePanel == PANEL_EMOJI ? PANEL_KEYS : PANEL_EMOJI); }
        });
        toolbarRow.addView(emojiBtn, new LinearLayout.LayoutParams(dp(38), dp(36)));

        clipBtn = makeToolbarIcon("📋", new View.OnClickListener() {
            @Override public void onClick(View v) {
                clipboardPanel.refresh();
                showPanel(activePanel == PANEL_CLIPBOARD ? PANEL_KEYS : PANEL_CLIPBOARD);
            }
        });
        toolbarRow.addView(clipBtn, new LinearLayout.LayoutParams(dp(38), dp(36)));

        // Active STT Model pill (center expandable)
        modelChip = new TextView(this);
        modelChip.setGravity(Gravity.CENTER);
        modelChip.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f);
        modelChip.setTypeface(Typeface.create("sans-serif-medium", Typeface.BOLD));
        modelChip.setSingleLine(true);
        modelChip.setEllipsize(TextUtils.TruncateAt.END);
        modelChip.setPadding(dp(10), dp(4), dp(10), dp(4));
        modelChip.setOnClickListener(new View.OnClickListener() {
            @Override public void onClick(View v) {
                loadCatalogFromNative();
                showPanel(activePanel == PANEL_MODELS ? PANEL_KEYS : PANEL_MODELS);
            }
        });
        LinearLayout.LayoutParams mlp = new LinearLayout.LayoutParams(0, dp(30), 1f);
        mlp.leftMargin = dp(4);
        mlp.rightMargin = dp(4);
        toolbarRow.addView(modelChip, mlp);

        incognitoBadge = new TextView(this);
        incognitoBadge.setText("🔒");
        incognitoBadge.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f);
        incognitoBadge.setGravity(Gravity.CENTER);
        incognitoBadge.setVisibility(View.GONE);
        toolbarRow.addView(incognitoBadge, new LinearLayout.LayoutParams(dp(24), dp(30)));

        langChip = new TextView(this);
        langChip.setGravity(Gravity.CENTER);
        langChip.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10.5f);
        langChip.setTypeface(Typeface.create("sans-serif-medium", Typeface.BOLD));
        langChip.setPadding(dp(7), dp(4), dp(7), dp(4));
        langChip.setOnClickListener(new View.OnClickListener() {
            @Override public void onClick(View v) {
                showPanel(activePanel == PANEL_LANG ? PANEL_KEYS : PANEL_LANG);
            }
        });
        LinearLayout.LayoutParams llp = new LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, dp(30));
        llp.rightMargin = dp(2);
        toolbarRow.addView(langChip, llp);

        settingsBtn = makeToolbarIcon("⚙", new View.OnClickListener() {
            @Override public void onClick(View v) { openQuickSttApp(); }
        });
        toolbarRow.addView(settingsBtn, new LinearLayout.LayoutParams(dp(34), dp(36)));

        // Gboard-style right-edge Mic button
        micBtn = new TextView(this);
        micBtn.setText("🎙");
        micBtn.setGravity(Gravity.CENTER);
        micBtn.setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f);
        micBtn.setOnClickListener(new View.OnClickListener() {
            @Override public void onClick(View v) {
                onMicButtonTapped();
            }
        });
        LinearLayout.LayoutParams micLp = new LinearLayout.LayoutParams(dp(42), dp(34));
        micLp.leftMargin = dp(2);
        toolbarRow.addView(micBtn, micLp);
    }

    private void buildSuggestionRow() {
        suggestionRow = new LinearLayout(this);
        suggestionRow.setOrientation(LinearLayout.HORIZONTAL);
        suggestionRow.setGravity(Gravity.CENTER_VERTICAL);
        suggestionRow.setPadding(dp(6), dp(4), dp(6), dp(4));
        suggestionRow.setVisibility(View.GONE);

        suggestBackBtn = makeToolbarIcon("›", new View.OnClickListener() {
            @Override public void onClick(View v) {
                currentWord = "";
                updateStripMode(false);
            }
        });
        suggestionRow.addView(suggestBackBtn, new LinearLayout.LayoutParams(dp(34), dp(36)));

        for (int i = 0; i < 3; i++) {
            final int slotIdx = i;
            TextView tv = new TextView(this);
            tv.setGravity(Gravity.CENTER);
            tv.setSingleLine(true);
            tv.setEllipsize(TextUtils.TruncateAt.END);
            tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, i == 1 ? 14.5f : 13.5f);
            tv.setTypeface(Typeface.create("sans-serif-medium", i == 1 ? Typeface.BOLD : Typeface.NORMAL));
            tv.setOnClickListener(new View.OnClickListener() {
                @Override public void onClick(View v) {
                    CharSequence t = suggestSlots[slotIdx].getText();
                    if (t != null && t.length() > 0) {
                        acceptSuggestion(t.toString());
                    }
                }
            });
            suggestSlots[i] = tv;
            suggestionRow.addView(tv, new LinearLayout.LayoutParams(0, dp(36), 1f));
        }

        // Quick mic right inside suggestion strip too!
        TextView stripMic = makeToolbarIcon("🎙", new View.OnClickListener() {
            @Override public void onClick(View v) { onMicButtonTapped(); }
        });
        suggestionRow.addView(stripMic, new LinearLayout.LayoutParams(dp(40), dp(36)));
    }

    private void buildPanels() {
        // 1. Main Gboard Keyboard View
        keyboardView = new KeyboardView(this, new KeyboardView.Listener() {
            @Override public void onText(String text) { handleCharCommit(text); }
            @Override public void onBackspace() { handleBackspace(); }
            @Override public void onBackspaceWord() { handleBackspaceWord(); }
            @Override public void onEnter() { handleEditorAction(); }
            @Override public void onShiftToggle(boolean lock) { handleShiftToggle(lock); }
            @Override public void onModeSwitch(int mode) {
                if (mode == 3) {
                    showPanel(PANEL_EMOJI);
                } else {
                    kbMode = mode;
                    pushKeyboardConfig();
                }
            }
            @Override public void onGlobeTap() { cycleLanguage(); }
            @Override public void onGlobeLongPress() { switchBackToKeyboard(); }
            @Override public void onCursorMove(int deltaChars) { moveCursor(deltaChars); }
            @Override public void onGlideWord(String word) { handleGlideWord(word); }
            @Override public void onOneHandedChange(String side) {
                oneHanded = side;
                saveSettingNative("kb_one_handed", side);
                pushKeyboardConfig();
            }
            @Override public void onSpaceTap() { handleSpaceTap(); }
            @Override public void onSpaceLongPress() { showPanel(PANEL_LANG); }
            @Override public void onFeedback(boolean playSound) {
                if (playSound) {
                    try {
                        AudioManager am = (AudioManager) getSystemService(Context.AUDIO_SERVICE);
                        if (am != null) am.playSoundEffect(AudioManager.FX_KEY_CLICK, 0.4f);
                    } catch (Throwable ignored) {
                    }
                }
            }
        });
        panelHost.addView(keyboardView, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT));

        // 2. Inline Voice Dictation Panel
        voicePanel = new VoicePanelView(this, new VoicePanelView.Listener() {
            @Override public void onMicToggle() { Bubble.dispatchAction(Bubble.ACTION_RECORD); }
            @Override public void onCancelTurn() {
                // ✕ only discards an active take. When the panel is idle it
                // must not touch the loaded model (ACTION_DISCARD offloads it).
                if (liveRecording || liveBusy) {
                    Bubble.dispatchAction(Bubble.ACTION_DISCARD);
                }
                liveRecording = false;
                liveBusy = false;
                livePartial = "";
                liveError = false;
                liveStateLabel = activeModelLoaded ? "Ready" : "Tap mic to speak";
                updateVoicePanelMeta();
                showPanel(PANEL_KEYS);
            }
            @Override public void onBackToKeys() { showPanel(PANEL_KEYS); }
            @Override public void onOpenModels() {
                loadCatalogFromNative();
                showPanel(PANEL_MODELS);
            }
            @Override public void onOpenLanguages() { showPanel(PANEL_LANG); }
            @Override public void onToggleStyle() {
                transcriptStyle = "clean".equalsIgnoreCase(transcriptStyle) ? "verbatim" : "clean";
                try { nativeSetStyle(transcriptStyle); } catch (Throwable ignored) {}
                updateVoicePanelMeta();
            }
            @Override public void onBackspace() { handleBackspace(); }
            @Override public void onSpace() { handleSpaceTap(); }
            @Override public void onEnter() { handleEditorAction(); }
        });
        panelHost.addView(voicePanel, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT));

        // 3. Emoji Panel
        emojiPanel = new EmojiPanelView(this, new EmojiPanelView.Listener() {
            @Override public void onEmoji(String emoji) { commitTextSimple(emoji); }
            @Override public void onBackspace() { handleBackspace(); }
            @Override public void onBack() { showPanel(PANEL_KEYS); }
        });
        panelHost.addView(emojiPanel, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT));

        // 4. Clipboard Panel
        clipboardPanel = new ClipboardPanelView(this, new ClipboardPanelView.Listener() {
            @Override public void onBack() { showPanel(PANEL_KEYS); }
            @Override public void onPaste(String text) {
                commitTextSimple(text);
                showPanel(PANEL_KEYS);
            }
            @Override public void onChanged() { }
        });
        panelHost.addView(clipboardPanel, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT));

        // 5. In-Keyboard STT Model Switcher & Downloader
        modelSheet = new ModelSheetView(this, new ModelSheetView.Listener() {
            @Override public void onBack() { showPanel(PANEL_KEYS); }
            @Override public void onSelectLocal(int index) {
                try { nativeSelectModel(index); } catch (Throwable ignored) {}
                loadCatalogFromNative();
                updateVoicePanelMeta();
                pushKeyboardConfig();
            }
            @Override public void onDownloadLocal(int index) {
                try { nativeDownloadModel(index); } catch (Throwable ignored) {}
                loadCatalogFromNative();
            }
            @Override public void onCancelDownload() {
                try { nativeCancelDownload(); } catch (Throwable ignored) {}
                ModelDownloader.cancel();
                loadCatalogFromNative();
            }
            @Override public void onUnload() {
                try { nativeUnloadModel(); } catch (Throwable ignored) {}
                loadCatalogFromNative();
            }
            @Override public void onSelectApi(String provider, String model) {
                try { nativeSelectApiModel(provider, model); } catch (Throwable ignored) {}
                loadCatalogFromNative();
                pushKeyboardConfig();
            }
            @Override public void onOpenAppModels() { openQuickSttApp(); }
        });
        panelHost.addView(modelSheet, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT));

        // 6. Quick Tools Menu
        quickMenu = new QuickMenuView(this, new QuickMenuView.Listener() {
            @Override public void onBack() { showPanel(PANEL_KEYS); }
            @Override public void onOpenModels() {
                loadCatalogFromNative();
                showPanel(PANEL_MODELS);
            }
            @Override public void onOpenLanguages() { showPanel(PANEL_LANG); }
            @Override public void onCycleTheme() {
                theme = KeyboardTheme.nextAfter(theme.id);
                saveSettingNative("kb_theme", theme.id);
                applyThemeToAll();
            }
            @Override public void onToggleNumberRow() {
                numberRow = !numberRow;
                saveSettingNative("kb_number_row", numberRow ? "1" : "0");
                pushKeyboardConfig();
                refreshQuickMenu();
            }
            @Override public void onToggleOneHanded() {
                if ("off".equals(oneHanded)) oneHanded = "right";
                else if ("right".equals(oneHanded)) oneHanded = "left";
                else oneHanded = "off";
                saveSettingNative("kb_one_handed", oneHanded);
                pushKeyboardConfig();
                refreshQuickMenu();
            }
            @Override public void onToggleGlide() {
                glideTyping = !glideTyping;
                saveSettingNative("kb_glide_typing", glideTyping ? "1" : "0");
                pushKeyboardConfig();
                refreshQuickMenu();
            }
            @Override public void onToggleSuggestions() {
                suggestionsEnabled = !suggestionsEnabled;
                saveSettingNative("kb_suggestions", suggestionsEnabled ? "1" : "0");
                if (!suggestionsEnabled) updateStripMode(false);
                refreshQuickMenu();
            }
            @Override public void onToggleHaptics() {
                haptics = !haptics;
                saveSettingNative("kb_haptics", haptics ? "1" : "0");
                pushKeyboardConfig();
                refreshQuickMenu();
            }
            @Override public void onCycleHeight() {
                if ("compact".equals(heightMode)) heightMode = "normal";
                else if ("normal".equals(heightMode)) heightMode = "tall";
                else heightMode = "compact";
                saveSettingNative("kb_height", heightMode);
                pushKeyboardConfig();
                refreshQuickMenu();
            }
            @Override public void onSwitchIme() { switchBackToKeyboard(); }
            @Override public void onOpenApp() { openQuickSttApp(); }
        });
        panelHost.addView(quickMenu, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT));

        // 7. Language Picker
        languagePicker = new LanguagePickerView(this, new LanguagePickerView.Listener() {
            @Override public void onBack() { showPanel(PANEL_KEYS); }
            @Override public void onPickLanguage(String code) {
                lang = code;
                try { nativeSetLanguage(code); } catch (Throwable ignored) {}
                updateToolbarChips();
                updateVoicePanelMeta();
                pushKeyboardConfig();
                showPanel(liveRecording ? PANEL_VOICE : PANEL_KEYS);
            }
        });
        panelHost.addView(languagePicker, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT));
    }

    private void onMicButtonTapped() {
        loadCatalogFromNative();
        updateVoicePanelMeta();
        if (activePanel != PANEL_VOICE) {
            showPanel(PANEL_VOICE);
            if (!liveRecording && !liveBusy) {
                Bubble.dispatchAction(Bubble.ACTION_RECORD);
            }
        } else {
            Bubble.dispatchAction(Bubble.ACTION_RECORD);
        }
    }

    private void showPanel(int panel) {
        activePanel = panel;
        if (panelHost == null) return;
        keyboardView.setVisibility(panel == PANEL_KEYS ? View.VISIBLE : View.GONE);
        voicePanel.setVisibility(panel == PANEL_VOICE ? View.VISIBLE : View.GONE);
        emojiPanel.setVisibility(panel == PANEL_EMOJI ? View.VISIBLE : View.GONE);
        clipboardPanel.setVisibility(panel == PANEL_CLIPBOARD ? View.VISIBLE : View.GONE);
        modelSheet.setVisibility(panel == PANEL_MODELS ? View.VISIBLE : View.GONE);
        quickMenu.setVisibility(panel == PANEL_MENU ? View.VISIBLE : View.GONE);
        languagePicker.setVisibility(panel == PANEL_LANG ? View.VISIBLE : View.GONE);
        stripContainer.setVisibility(panel == PANEL_VOICE ? View.GONE : View.VISIBLE);

        if (panel == PANEL_EMOJI) {
            emojiPanel.refreshRecentIfActive();
        } else if (panel == PANEL_MENU) {
            refreshQuickMenu();
        } else if (panel == PANEL_LANG) {
            languagePicker.render(theme, lang);
        } else if (panel == PANEL_MODELS) {
            if (modelSheet != null && !lastCatalogRaw.isEmpty()) {
                modelSheet.renderCatalog(lastCatalogRaw);
            }
        } else if (panel == PANEL_VOICE) {
            voicePanel.startAnimation();
            updateVoicePanelMeta();
        }
    }

    private void applyThemeToAll() {
        if (rootLayout == null) return;
        rootLayout.setBackgroundColor(theme.bg);
        stripContainer.setBackgroundColor(theme.toolbarBg);
        navInsetSpacer.setBackgroundColor(theme.bg);

        menuBtn.setTextColor(theme.toolbarIcon);
        emojiBtn.setTextColor(theme.toolbarIcon);
        clipBtn.setTextColor(theme.toolbarIcon);
        settingsBtn.setTextColor(theme.toolbarIcon);
        suggestBackBtn.setTextColor(theme.toolbarIcon);
        for (TextView tv : suggestSlots) {
            tv.setTextColor(theme.keyText);
        }
        updateToolbarChips();

        if (keyboardView != null) pushKeyboardConfig();
        if (voicePanel != null) voicePanel.setTheme(theme);
        if (emojiPanel != null) emojiPanel.setTheme(theme);
        if (clipboardPanel != null) clipboardPanel.setTheme(theme);
        if (modelSheet != null) modelSheet.setTheme(theme);
        if (quickMenu != null && activePanel == PANEL_MENU) refreshQuickMenu();
        if (languagePicker != null && activePanel == PANEL_LANG) languagePicker.render(theme, lang);
    }

    private void updateToolbarChips() {
        if (modelChip == null) return;
        String dot = liveBusy ? "◌ " : (activeModelLoaded ? "● " : "○ ");
        modelChip.setText(dot + activeModelShort);
        stylePill(modelChip, activeModelLoaded ? theme.chipActiveBg : theme.chipBg,
                activeModelLoaded ? theme.chipActiveText : theme.keyText);

        langChip.setText(KeyboardLayouts.shortBadge(lang));
        stylePill(langChip, theme.chipBg, theme.keyText);

        if (liveRecording) {
            stylePill(micBtn, theme.danger, 0xFFFFFFFF);
        } else if (liveBusy) {
            stylePill(micBtn, theme.accentSoft, theme.accent);
        } else {
            stylePill(micBtn, theme.accent, theme.accentText);
        }

        if (incognitoBadge != null) {
            incognitoBadge.setVisibility(sensitiveField ? View.VISIBLE : View.GONE);
        }
    }

    private void refreshQuickMenu() {
        if (quickMenu == null) return;
        quickMenu.render(theme, activeModelShort, KeyboardLayouts.shortBadge(lang),
                numberRow, oneHanded, glideTyping, suggestionsEnabled, haptics, heightMode);
    }

    private void pushKeyboardConfig() {
        if (keyboardView == null) return;
        keyboardView.configure(theme, lang, activeModelShort, kbMode, shifted, capsLock,
                numberRow, true, haptics, keySound, glideTyping, heightMode,
                oneHanded, imeAction, emailField, urlField);
    }

    private void updateVoicePanelMeta() {
        if (voicePanel == null) return;
        voicePanel.setMeta(activeModelName, activeModelShort, KeyboardLayouts.shortBadge(lang),
                transcriptStyle, activeSupportsStyle, activeModelLoaded);
        voicePanel.updateState(liveStateLabel, liveRecording, liveBusy, liveLevel, livePartial, liveError);
    }

    private void updateStripMode(boolean showSuggestions) {
        if (toolbarRow == null || suggestionRow == null) return;
        if (showSuggestions && suggestionsEnabled && !sensitiveField && kbMode == KeyboardView.MODE_ALPHA) {
            toolbarRow.setVisibility(View.GONE);
            suggestionRow.setVisibility(View.VISIBLE);
        } else {
            suggestionRow.setVisibility(View.GONE);
            toolbarRow.setVisibility(View.VISIBLE);
        }
    }

    private void refreshSuggestions() {
        if (!suggestionsEnabled || sensitiveField || kbMode != KeyboardView.MODE_ALPHA
                || !KeyboardLayouts.supportsLatinSuggestions(lang)) {
            updateStripMode(false);
            return;
        }
        if (currentWord.isEmpty()) {
            updateStripMode(false);
            return;
        }
        List<String> cands = SuggestionEngine.suggestPrefix(this, currentWord, lastWordBeforeCursor());
        for (int i = 0; i < 3; i++) {
            suggestSlots[i].setText(i < cands.size() ? cands.get(i) : "");
            suggestSlots[i].setTextColor(i == 1 ? theme.accent : theme.keyText);
        }
        updateStripMode(true);
    }

    // ── EditorInfo lifecycle ────────────────────────────────────────────────

    @Override
    public void onStartInput(EditorInfo attribute, boolean restarting) {
        super.onStartInput(attribute, restarting);
        instance = this;
        lastEditorInfo = attribute;
        Overlay.initNative(this);
        ClipboardStore.attach(this);
        Bubble.ensureWatcher(this);
        configureForEditor(attribute);
        if (!restarting) {
            beginTurn();
            currentWord = "";
        }
        Bubble.onImeActive(this, isEditableEditor(attribute));
    }

    @Override
    public void onStartInputView(EditorInfo info, boolean restarting) {
        super.onStartInputView(info, restarting);
        instance = this;
        lastEditorInfo = info;
        loadSettingsFromNative();
        loadCatalogFromNative();
        configureForEditor(info);
        applyThemeToAll();
        if (liveRecording || liveBusy) {
            showPanel(PANEL_VOICE);
        } else {
            showPanel(PANEL_KEYS);
        }
        refreshAutoCaps();
        updateStripMode(false);
        Bubble.onImeActive(this, isEditableEditor(info));
    }

    private void configureForEditor(EditorInfo info) {
        sensitiveField = isSensitiveEditor(info);
        if (info == null) {
            imeAction = EditorInfo.IME_ACTION_NONE;
            emailField = false;
            urlField = false;
            kbMode = KeyboardView.MODE_ALPHA;
            return;
        }
        int cls = info.inputType & InputType.TYPE_MASK_CLASS;
        int var = info.inputType & InputType.TYPE_MASK_VARIATION;
        imeAction = info.imeOptions & EditorInfo.IME_MASK_ACTION;
        emailField = (cls == InputType.TYPE_CLASS_TEXT)
                && (var == InputType.TYPE_TEXT_VARIATION_EMAIL_ADDRESS
                || var == InputType.TYPE_TEXT_VARIATION_WEB_EMAIL_ADDRESS);
        urlField = (cls == InputType.TYPE_CLASS_TEXT) && (var == InputType.TYPE_TEXT_VARIATION_URI);
        if (cls == InputType.TYPE_CLASS_NUMBER || cls == InputType.TYPE_CLASS_PHONE
                || cls == InputType.TYPE_CLASS_DATETIME) {
            kbMode = KeyboardView.MODE_NUMPAD;
        } else {
            kbMode = KeyboardView.MODE_ALPHA;
        }
    }

    @Override
    public void onUpdateSelection(int oldSelStart, int oldSelEnd, int newSelStart, int newSelEnd,
                                  int candidatesStart, int candidatesEnd) {
        super.onUpdateSelection(oldSelStart, oldSelEnd, newSelStart, newSelEnd, candidatesStart, candidatesEnd);
        if (!liveRecording && Math.abs(newSelStart - oldSelStart) > 1) {
            currentWord = "";
            updateStripMode(false);
            refreshAutoCaps();
        }
    }

    @Override
    public void onWindowShown() {
        super.onWindowShown();
        instance = this;
        Bubble.onImeActive(this, true);
    }

    @Override
    public void onFinishInputView(boolean finishingInput) {
        if (finishingInput) {
            Bubble.onImeActive(this, false);
        }
        super.onFinishInputView(finishingInput);
    }

    @Override
    public void onWindowHidden() {
        Bubble.onImeActive(this, false);
        super.onWindowHidden();
    }

    @Override
    public void onFinishInput() {
        beginTurn();
        currentWord = "";
        lastEditorInfo = null;
        Bubble.onImeActive(this, false);
        super.onFinishInput();
    }

    @Override
    public void onDestroy() {
        Bubble.onImeActive(this, false);
        if (voicePanel != null) voicePanel.stopAnimation();
        if (instance == this) instance = null;
        super.onDestroy();
    }

    // ── Text editing actions ────────────────────────────────────────────────

    private void handleCharCommit(String text) {
        if (text == null || text.isEmpty()) return;
        InputConnection ic = getCurrentInputConnection();
        if (ic == null) return;

        ic.commitText(text, 1);

        boolean isWordChar = text.length() == 1 && (Character.isLetter(text.charAt(0)) || text.charAt(0) == '\'');
        if (kbMode == KeyboardView.MODE_ALPHA && isWordChar) {
            currentWord += text;
            refreshSuggestions();
        } else {
            if (!currentWord.isEmpty()) {
                SuggestionEngine.learnWord(this, currentWord, sensitiveField);
            }
            currentWord = "";
            updateStripMode(false);
        }

        if (shifted && !capsLock && kbMode == KeyboardView.MODE_ALPHA) {
            shifted = false;
            if (keyboardView != null) keyboardView.setShiftState(false, false);
        }
        if (".".equals(text) || "!".equals(text) || "?".equals(text)) {
            refreshAutoCaps();
        }
    }

    private void commitTextSimple(String text) {
        InputConnection ic = getCurrentInputConnection();
        if (ic != null && text != null) {
            ic.commitText(text, 1);
            currentWord = "";
            updateStripMode(false);
        }
    }

    private void handleSpaceTap() {
        InputConnection ic = getCurrentInputConnection();
        if (ic == null) return;

        long now = System.currentTimeMillis();
        if (doubleSpacePeriod && (now - lastSpaceTapMs) < 340L && currentWord.isEmpty()) {
            CharSequence before = ic.getTextBeforeCursor(2, 0);
            if (before != null && before.length() == 2 && before.charAt(1) == ' '
                    && Character.isLetterOrDigit(before.charAt(0))) {
                ic.beginBatchEdit();
                ic.deleteSurroundingText(1, 0);
                ic.commitText(KeyboardLayouts.periodKey(lang) + " ", 1);
                ic.endBatchEdit();
                lastSpaceTapMs = 0L;
                refreshAutoCaps();
                return;
            }
        }
        lastSpaceTapMs = now;

        if (!currentWord.isEmpty()) {
            SuggestionEngine.learnWord(this, currentWord, sensitiveField);
            currentWord = "";
        }
        ic.commitText(" ", 1);
        updateStripMode(false);
        refreshAutoCaps();
    }

    private void handleGlideWord(String word) {
        InputConnection ic = getCurrentInputConnection();
        if (ic == null || word == null || word.isEmpty()) return;
        CharSequence before = ic.getTextBeforeCursor(1, 0);
        boolean needSpace = before != null && before.length() > 0 && !Character.isWhitespace(before.charAt(0));
        ic.commitText((needSpace ? " " : "") + word + " ", 1);
        SuggestionEngine.learnWord(this, word, sensitiveField);
        currentWord = "";
        updateStripMode(false);
        if (shifted && !capsLock) {
            shifted = false;
            if (keyboardView != null) keyboardView.setShiftState(false, false);
        }
        refreshAutoCaps();
    }

    private void acceptSuggestion(String word) {
        InputConnection ic = getCurrentInputConnection();
        if (ic == null) return;
        ic.beginBatchEdit();
        if (!currentWord.isEmpty()) {
            ic.deleteSurroundingText(currentWord.length(), 0);
        }
        ic.commitText(word + " ", 1);
        ic.endBatchEdit();
        SuggestionEngine.learnWord(this, word, sensitiveField);
        currentWord = "";
        updateStripMode(false);
        refreshAutoCaps();
    }

    private void handleShiftToggle(boolean doubleTap) {
        if (doubleTap) {
            capsLock = !capsLock;
            shifted = capsLock;
        } else if (capsLock) {
            capsLock = false;
            shifted = false;
        } else {
            shifted = !shifted;
        }
        if (keyboardView != null) {
            keyboardView.setShiftState(shifted, capsLock);
        }
    }

    private void refreshAutoCaps() {
        if (!autoCaps || capsLock || !KeyboardLayouts.isCasedScript(lang)) return;
        InputConnection ic = getCurrentInputConnection();
        if (ic == null) return;
        try {
            int caps = ic.getCursorCapsMode(getCurrentInputEditorInfo() != null
                    ? getCurrentInputEditorInfo().inputType : InputType.TYPE_CLASS_TEXT);
            boolean shouldCap = (caps != 0);
            if (!shouldCap) {
                CharSequence before = ic.getTextBeforeCursor(1, 0);
                if (before == null || before.length() == 0) {
                    shouldCap = true;
                }
            }
            if (shouldCap != shifted) {
                shifted = shouldCap;
                if (keyboardView != null) keyboardView.setShiftState(shifted, capsLock);
            }
        } catch (Throwable ignored) {
        }
    }

    private void moveCursor(int deltaChars) {
        InputConnection ic = getCurrentInputConnection();
        if (ic == null || deltaChars == 0) return;
        int code = deltaChars < 0 ? KeyEvent.KEYCODE_DPAD_LEFT : KeyEvent.KEYCODE_DPAD_RIGHT;
        int count = Math.min(8, Math.abs(deltaChars));
        for (int i = 0; i < count; i++) {
            ic.sendKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, code));
            ic.sendKeyEvent(new KeyEvent(KeyEvent.ACTION_UP, code));
        }
    }

    void handleBackspace() {
        try {
            InputConnection ic = getCurrentInputConnection();
            if (ic == null) return;
            CharSequence selected = ic.getSelectedText(0);
            if (!TextUtils.isEmpty(selected)) {
                ic.commitText("", 1);
                currentWord = "";
            } else {
                // Grapheme / surrogate-pair safe delete for emojis
                CharSequence before = ic.getTextBeforeCursor(2, 0);
                int del = 1;
                if (before != null && before.length() >= 2) {
                    char last = before.charAt(before.length() - 1);
                    char prev = before.charAt(before.length() - 2);
                    if (Character.isLowSurrogate(last) && Character.isHighSurrogate(prev)) {
                        del = 2;
                    }
                }
                ic.deleteSurroundingText(del, 0);
                if (currentWord.length() >= del) {
                    currentWord = currentWord.substring(0, currentWord.length() - del);
                } else {
                    currentWord = "";
                }
            }
            refreshSuggestions();
            refreshAutoCaps();
        } catch (Throwable ignored) {
        }
    }

    void handleBackspaceWord() {
        try {
            InputConnection ic = getCurrentInputConnection();
            if (ic == null) return;
            CharSequence before = ic.getTextBeforeCursor(32, 0);
            if (before == null || before.length() == 0) return;
            int end = before.length();
            int i = end;
            while (i > 0 && Character.isWhitespace(before.charAt(i - 1))) i--;
            while (i > 0 && !Character.isWhitespace(before.charAt(i - 1))) i--;
            int count = end - i;
            if (count > 0) {
                ic.deleteSurroundingText(count, 0);
            }
            currentWord = "";
            updateStripMode(false);
            refreshAutoCaps();
        } catch (Throwable ignored) {
        }
    }

    void handleEditorAction() {
        try {
            InputConnection ic = getCurrentInputConnection();
            if (ic == null) return;
            if (!currentWord.isEmpty()) {
                SuggestionEngine.learnWord(this, currentWord, sensitiveField);
                currentWord = "";
            }
            EditorInfo info = getCurrentInputEditorInfo();
            if (info == null) info = lastEditorInfo;
            int action = info != null
                    ? (info.imeOptions & EditorInfo.IME_MASK_ACTION) : EditorInfo.IME_ACTION_UNSPECIFIED;
            boolean multiLine = info != null && (info.inputType & InputType.TYPE_TEXT_FLAG_MULTI_LINE) != 0;
            if (action != EditorInfo.IME_ACTION_UNSPECIFIED
                    && action != EditorInfo.IME_ACTION_NONE
                    && !(multiLine && action == EditorInfo.IME_ACTION_DONE)) {
                ic.performEditorAction(action);
            } else {
                ic.sendKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_ENTER));
                ic.sendKeyEvent(new KeyEvent(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_ENTER));
            }
            updateStripMode(false);
            refreshAutoCaps();
        } catch (Throwable ignored) {
        }
    }

    private String lastWordBeforeCursor() {
        try {
            InputConnection ic = getCurrentInputConnection();
            if (ic == null) return "";
            CharSequence cs = ic.getTextBeforeCursor(24, 0);
            if (cs == null) return "";
            String s = cs.toString().trim();
            int sp = s.lastIndexOf(' ');
            return sp >= 0 ? s.substring(sp + 1) : s;
        } catch (Throwable t) {
            return "";
        }
    }

    private void cycleLanguage() {
        int next = 0;
        for (int i = 0; i < KeyboardLayouts.LANGUAGES.length; i++) {
            if (KeyboardLayouts.LANGUAGES[i][0].equals(lang)) {
                next = (i + 1) % KeyboardLayouts.LANGUAGES.length;
                break;
            }
        }
        lang = KeyboardLayouts.LANGUAGES[next][0];
        try { nativeSetLanguage(lang); } catch (Throwable ignored) {}
        updateToolbarChips();
        updateVoicePanelMeta();
        pushKeyboardConfig();
    }

    private void openQuickSttApp() {
        try {
            Intent intent = new Intent();
            intent.setClassName(this, "android.app.NativeActivity");
            intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_SINGLE_TOP);
            startActivity(intent);
        } catch (Throwable ignored) {
        }
    }

    // ── Native sync helpers ─────────────────────────────────────────────────

    private void loadSettingsFromNative() {
        try {
            String raw = nativeGetSettingsJson();
            if (raw == null || raw.isEmpty()) return;
            JSONObject o = new JSONObject(raw);
            theme = KeyboardTheme.byId(o.optString("kb_theme", theme.id));
            heightMode = o.optString("kb_height", heightMode);
            numberRow = o.optBoolean("kb_number_row", numberRow);
            haptics = o.optBoolean("kb_haptics", haptics);
            keySound = o.optBoolean("kb_sound", keySound);
            autoCaps = o.optBoolean("kb_auto_caps", autoCaps);
            doubleSpacePeriod = o.optBoolean("kb_double_space_period", doubleSpacePeriod);
            glideTyping = o.optBoolean("kb_glide_typing", glideTyping);
            suggestionsEnabled = o.optBoolean("kb_suggestions", suggestionsEnabled);
            oneHanded = o.optString("kb_one_handed", oneHanded);
            String l = o.optString("language", lang);
            if (!l.isEmpty()) lang = l;
            String s = o.optString("transcript_style", transcriptStyle);
            if (!s.isEmpty()) transcriptStyle = s;
        } catch (Throwable ignored) {
        }
    }

    private void loadCatalogFromNative() {
        try {
            String raw = nativeGetCatalogJson();
            if (raw == null || raw.isEmpty()) return;
            lastCatalogRaw = raw;
            JSONObject o = new JSONObject(raw);
            activeModelName = o.optString("active_name", activeModelName);
            activeModelShort = o.optString("active_short", activeModelShort);
            activeModelLoaded = o.optBoolean("model_loaded", false);
            activeSupportsStyle = o.optBoolean("active_supports_style", false);
            String l = o.optString("language", lang);
            if (!l.isEmpty()) lang = l;
            String s = o.optString("transcript_style", transcriptStyle);
            if (!s.isEmpty()) transcriptStyle = s;
            // Only rebuild the model sheet while it is on screen; otherwise
            // background download progress would re-inflate 10 cards
            // several times a second behind a hidden panel. showPanel()
            // renders the cached catalog the moment the sheet is opened.
            if (modelSheet != null && activePanel == PANEL_MODELS) {
                modelSheet.renderCatalog(raw);
            }
            updateToolbarChips();
            updateVoicePanelMeta();
        } catch (Throwable ignored) {
        }
    }

    private void saveSettingNative(String key, String value) {
        try { nativeSaveSetting(key, value); } catch (Throwable ignored) {}
    }

    // ── Static callbacks called from Rust / Bubble ──────────────────────────

    public static void refreshCatalogFromNative() {
        final QuickSttInputMethodService svc = instance;
        if (svc == null) return;
        svc.main.post(new Runnable() {
            @Override public void run() {
                svc.loadCatalogFromNative();
                svc.pushKeyboardConfig();
            }
        });
    }

    public static void refreshSettingsFromNative() {
        final QuickSttInputMethodService svc = instance;
        if (svc == null) return;
        svc.main.post(new Runnable() {
            @Override public void run() {
                svc.loadSettingsFromNative();
                svc.applyThemeToAll();
            }
        });
    }

    public static void syncState(String state, boolean recording, boolean busy, float level) {
        syncVoiceState(state, recording, busy, level, null, false);
    }

    public static void syncVoiceState(final String state, final boolean recording,
                                      final boolean busy, final float level,
                                      final String partial, final boolean isError) {
        if (state != null && !state.trim().isEmpty()) {
            liveStateLabel = state.trim();
        }
        liveRecording = recording;
        liveBusy = busy;
        liveLevel = level;
        if (partial != null) {
            livePartial = partial;
        }
        liveError = isError;
        QuickSttAccessibilityService.syncState(recording, busy);
        final QuickSttInputMethodService svc = instance;
        if (svc != null) {
            svc.main.post(new Runnable() {
                @Override public void run() {
                    svc.updateToolbarChips();
                    svc.updateVoicePanelMeta();
                    if ((recording || busy) && svc.activePanel != PANEL_VOICE) {
                        svc.showPanel(PANEL_VOICE);
                    }
                }
            });
        }
    }

    // ── Static Editor / IME utility APIs (kept compatible with Overlay/Bubble/Rust) ──

    private static boolean isEditableEditor(EditorInfo attribute) {
        if (attribute == null) return false;
        int cls = attribute.inputType & InputType.TYPE_MASK_CLASS;
        return cls != InputType.TYPE_NULL;
    }

    private static boolean isSensitiveEditor(EditorInfo info) {
        if (info == null) return false;
        if ((info.imeOptions & EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING) != 0) return true;
        int cls = info.inputType & InputType.TYPE_MASK_CLASS;
        int variation = info.inputType & InputType.TYPE_MASK_VARIATION;
        if (cls == InputType.TYPE_CLASS_TEXT) {
            return variation == InputType.TYPE_TEXT_VARIATION_PASSWORD
                    || variation == InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD
                    || variation == InputType.TYPE_TEXT_VARIATION_WEB_PASSWORD;
        }
        if (cls == InputType.TYPE_CLASS_NUMBER) {
            return variation == InputType.TYPE_NUMBER_VARIATION_PASSWORD;
        }
        return false;
    }

    public static boolean isCurrentFieldSensitive() {
        QuickSttInputMethodService svc = instance;
        EditorInfo info = null;
        if (svc != null) {
            try { info = svc.getCurrentInputEditorInfo(); } catch (Throwable ignored) {}
        }
        if (info == null) info = lastEditorInfo;
        return isSensitiveEditor(info);
    }

    public static boolean isEnabled(Context context) {
        if (context == null) return instance != null;
        try {
            InputMethodManager imm = (InputMethodManager) context.getSystemService(Context.INPUT_METHOD_SERVICE);
            if (imm != null) {
                List<InputMethodInfo> list = imm.getEnabledInputMethodList();
                if (list != null) {
                    String pkg = context.getPackageName();
                    for (InputMethodInfo info : list) {
                        if (info != null && pkg.equals(info.getPackageName())) return true;
                    }
                }
            }
        } catch (Throwable ignored) {}
        try {
            String enabled = Settings.Secure.getString(
                    context.getContentResolver(), Settings.Secure.ENABLED_INPUT_METHODS);
            return !TextUtils.isEmpty(enabled) && enabled.contains(context.getPackageName());
        } catch (Throwable ignored) {}
        return false;
    }

    public static boolean isSelected(Context context) {
        if (context == null) return instance != null;
        try {
            String def = Settings.Secure.getString(
                    context.getContentResolver(), Settings.Secure.DEFAULT_INPUT_METHOD);
            if (!TextUtils.isEmpty(def) && def.startsWith(context.getPackageName() + "/")) return true;
        } catch (Throwable ignored) {}
        return instance != null;
    }

    public static boolean isReady(Context context) {
        return isEnabled(context) && isSelected(context);
    }

    public static void maybeShowPendingPickerOnResume(final Context context) {
        if (!awaitingPickerOnResume || context == null) return;
        if (isEnabled(context) && !isSelected(context)) {
            awaitingPickerOnResume = false;
            new Handler(Looper.getMainLooper()).postDelayed(new Runnable() {
                @Override public void run() {
                    try {
                        InputMethodManager imm = (InputMethodManager) context.getSystemService(Context.INPUT_METHOD_SERVICE);
                        if (imm != null) imm.showInputMethodPicker();
                    } catch (Throwable ignored) {}
                }
            }, 280L);
        } else if (isSelected(context)) {
            awaitingPickerOnResume = false;
        }
    }

    public static String openSettingsOrPicker(final Context context) {
        try {
            if (isEnabled(context)) {
                awaitingPickerOnResume = false;
                final InputMethodManager imm = (InputMethodManager) context.getSystemService(Context.INPUT_METHOD_SERVICE);
                if (imm != null) {
                    new Handler(Looper.getMainLooper()).post(new Runnable() {
                        @Override public void run() {
                            try { imm.showInputMethodPicker(); } catch (Throwable ignored) {}
                        }
                    });
                    return "";
                }
            }
            awaitingPickerOnResume = true;
            Intent intent = new Intent(Settings.ACTION_INPUT_METHOD_SETTINGS);
            intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            context.startActivity(intent);
            return "";
        } catch (Throwable t) {
            return "keyboard settings could not be opened (" + t.getClass().getSimpleName() + ")";
        }
    }

    public static boolean cancelLiveTyping() {
        final QuickSttInputMethodService svc = instance;
        if (svc == null) return false;
        if (Looper.myLooper() == Looper.getMainLooper()) return svc.finishCancel();
        final AtomicBoolean ok = new AtomicBoolean(false);
        final CountDownLatch latch = new CountDownLatch(1);
        new Handler(Looper.getMainLooper()).post(new Runnable() {
            @Override public void run() {
                try { ok.set(svc.finishCancel()); } catch (Throwable ignored) {}
                finally { latch.countDown(); }
            }
        });
        try { latch.await(250, TimeUnit.MILLISECONDS); } catch (InterruptedException ignored) {}
        return ok.get();
    }

    private synchronized boolean finishCancel() {
        if (!turnStartedComposing) return false;
        try {
            InputConnection ic = getCurrentInputConnection();
            if (ic != null) {
                ic.beginBatchEdit();
                ic.setComposingText("", 1);
                ic.finishComposingText();
                ic.endBatchEdit();
            }
        } catch (Throwable ignored) {}
        turnStartedComposing = false;
        turnNeedsLeadingSpace = false;
        return true;
    }

    public static synchronized void beginTurn() {
        turnStartedComposing = false;
        turnNeedsLeadingSpace = false;
    }

    public static boolean hasFocusedTextBox() {
        final QuickSttInputMethodService svc = instance;
        if (svc == null) return false;
        if (Looper.myLooper() == Looper.getMainLooper()) return svc.hasActiveEditableField();
        final AtomicBoolean focused = new AtomicBoolean(false);
        final CountDownLatch latch = new CountDownLatch(1);
        new Handler(Looper.getMainLooper()).post(new Runnable() {
            @Override public void run() {
                try { focused.set(svc.hasActiveEditableField()); } catch (Throwable ignored) {}
                finally { latch.countDown(); }
            }
        });
        try { latch.await(200, TimeUnit.MILLISECONDS); } catch (InterruptedException ignored) {}
        return focused.get();
    }

    public static boolean typeLivePartial(final String partialText) {
        if (partialText == null || partialText.trim().isEmpty()) return false;
        return applyToInputConnection(partialText.trim(), false) == 1;
    }

    public static boolean commitFinalText(final String finalText) {
        try {
            if (finalText == null || finalText.trim().isEmpty()) return false;
            return applyToInputConnection(finalText.trim(), true) == 1;
        } finally {
            beginTurn();
        }
    }

    private static int applyToInputConnection(final String transcript, final boolean commit) {
        final QuickSttInputMethodService svc = instance;
        if (svc == null) return 0;
        if (Looper.myLooper() == Looper.getMainLooper()) return svc.applyOnMainThread(transcript, commit) ? 1 : 0;
        final AtomicInteger result = new AtomicInteger(0);
        final CountDownLatch latch = new CountDownLatch(1);
        new Handler(Looper.getMainLooper()).post(new Runnable() {
            @Override public void run() {
                try {
                    if (svc.applyOnMainThread(transcript, commit)) result.set(1);
                } catch (Throwable t) {
                    Log.w(TAG, "applyOnMainThread failed", t);
                } finally {
                    latch.countDown();
                }
            }
        });
        try { latch.await(300, TimeUnit.MILLISECONDS); } catch (InterruptedException ignored) {}
        return result.get();
    }

    private boolean hasActiveEditableField() {
        try {
            InputConnection ic = getCurrentInputConnection();
            if (ic == null) return false;
            return isEditableEditor(getCurrentInputEditorInfo()) || isInputViewShown();
        } catch (Throwable t) {
            return false;
        }
    }

    private synchronized boolean applyOnMainThread(String transcript, boolean commit) {
        InputConnection ic = getCurrentInputConnection();
        if (ic == null) return false;
        try {
            if (!turnStartedComposing) {
                CharSequence before = ic.getTextBeforeCursor(1, 0);
                turnNeedsLeadingSpace = before != null
                        && before.length() > 0
                        && !Character.isWhitespace(before.charAt(0));
                turnStartedComposing = true;
            }
            String display = (turnNeedsLeadingSpace ? " " : "") + transcript;
            ic.beginBatchEdit();
            boolean ok;
            if (commit) {
                ok = ic.commitText(display, 1);
                ic.finishComposingText();
                turnStartedComposing = false;
                turnNeedsLeadingSpace = false;
            } else {
                ok = ic.setComposingText(display, 1);
            }
            ic.endBatchEdit();
            return ok;
        } catch (Throwable t) {
            Log.w(TAG, "InputConnection update failed", t);
            return false;
        }
    }

    void switchBackToKeyboard() {
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                if (switchToPreviousInputMethod()) return;
            }
        } catch (Throwable ignored) {}
        try {
            InputMethodManager imm = (InputMethodManager) getSystemService(Context.INPUT_METHOD_SERVICE);
            if (imm != null) imm.showInputMethodPicker();
        } catch (Throwable ignored) {}
    }

    private TextView makeToolbarIcon(String glyph, View.OnClickListener onClick) {
        TextView tv = new TextView(this);
        tv.setText(glyph);
        tv.setGravity(Gravity.CENTER);
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 17f);
        tv.setOnClickListener(onClick);
        return tv;
    }

    private void stylePill(TextView tv, int bgColor, int fgColor) {
        GradientDrawable bg = new GradientDrawable();
        bg.setColor(bgColor);
        bg.setCornerRadius(dp(16));
        tv.setBackground(bg);
        tv.setTextColor(fgColor);
    }

    private int dp(float v) {
        return Math.round(TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP, v, getResources().getDisplayMetrics()));
    }
}
