package ai.quickstt.app;

import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.os.Bundle;
import android.text.InputType;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputMethodManager;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

/**
 * Interactive Keyboard Playground with real native {@link EditText} fields
 * (Chat/Multiline, Search, Email, URL, Number/Phone, Password) so users can
 * test the full QuickSTT Gboard-like keyboard and local STT models right from
 * inside the app.
 */
public final class KeyboardPlaygroundActivity extends Activity {

    private TextView imeStatusTv;
    private EditText primaryBox;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setBackgroundColor(0xFF0E0F12);
        root.setPadding(dp(16), dp(22), dp(16), dp(16));

        // Top bar
        LinearLayout top = new LinearLayout(this);
        top.setOrientation(LinearLayout.HORIZONTAL);
        top.setGravity(Gravity.CENTER_VERTICAL);

        TextView back = pill("← Back", 0xFF23252C, 0xFFF1F3F9);
        back.setOnClickListener(new View.OnClickListener() {
            @Override public void onClick(View v) { finish(); }
        });
        top.addView(back, new LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, dp(36)));

        TextView title = new TextView(this);
        title.setText("Try Keyboard");
        title.setTextSize(TypedValue.COMPLEX_UNIT_SP, 18f);
        title.setTypeface(Typeface.create("sans-serif-medium", Typeface.BOLD));
        title.setTextColor(0xFFF1F3F9);
        title.setPadding(dp(12), 0, 0, 0);
        top.addView(title, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

        TextView switcher = pill("Switch IME", 0xFFA8C7FA, 0xFF062E6F);
        switcher.setOnClickListener(new View.OnClickListener() {
            @Override public void onClick(View v) {
                QuickSttInputMethodService.openSettingsOrPicker(KeyboardPlaygroundActivity.this);
            }
        });
        top.addView(switcher, new LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, dp(36)));
        root.addView(top);

        imeStatusTv = new TextView(this);
        imeStatusTv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f);
        imeStatusTv.setTextColor(0xFF9EA3B0);
        imeStatusTv.setPadding(0, dp(10), 0, dp(12));
        root.addView(imeStatusTv);

        ScrollView scroll = new ScrollView(this);
        LinearLayout body = new LinearLayout(this);
        body.setOrientation(LinearLayout.VERTICAL);

        primaryBox = addField(body, "Message / Dictation (auto-caps, suggestions, glide, mic)",
                "Tap here and type or tap the mic…",
                InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_CAP_SENTENCES | InputType.TYPE_TEXT_FLAG_MULTI_LINE,
                EditorInfo.IME_ACTION_SEND, 3);
        addField(body, "Search (Search icon on Enter)",
                "Search anything…",
                InputType.TYPE_CLASS_TEXT,
                EditorInfo.IME_ACTION_SEARCH, 1);
        addField(body, "Email (@ and .com quick keys)",
                "name@example.com",
                InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_EMAIL_ADDRESS,
                EditorInfo.IME_ACTION_NEXT, 1);
        addField(body, "URL (/ and .com quick keys)",
                "https://github.com/xyzyt010/quickstt",
                InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI,
                EditorInfo.IME_ACTION_GO, 1);
        addField(body, "Phone / Number (Numpad layout)",
                "+1 555 0100",
                InputType.TYPE_CLASS_PHONE,
                EditorInfo.IME_ACTION_DONE, 1);
        addField(body, "Password (Private: no learning, no history)",
                "••••••••",
                InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD,
                EditorInfo.IME_ACTION_DONE, 1);

        scroll.addView(body);
        root.addView(scroll, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f));

        setContentView(root);
        updateStatus();

        root.postDelayed(new Runnable() {
            @Override public void run() {
                if (primaryBox != null) {
                    primaryBox.requestFocus();
                    InputMethodManager imm = (InputMethodManager) getSystemService(Context.INPUT_METHOD_SERVICE);
                    if (imm != null) {
                        imm.showSoftInput(primaryBox, InputMethodManager.SHOW_IMPLICIT);
                    }
                }
            }
        }, 180L);
    }

    @Override
    protected void onResume() {
        super.onResume();
        QuickSttInputMethodService.maybeShowPendingPickerOnResume(this);
        updateStatus();
    }

    private void updateStatus() {
        if (imeStatusTv == null) return;
        if (QuickSttInputMethodService.isReady(this)) {
            imeStatusTv.setText("✓ QuickSTT Keyboard is active — tap any field below to test typing, voice STT, languages, themes & Cohere 2.0.");
            imeStatusTv.setTextColor(0xFF81C995);
        } else if (QuickSttInputMethodService.isEnabled(this)) {
            imeStatusTv.setText("QuickSTT Keyboard is enabled. Tap “Switch IME” above to select it as your active keyboard.");
            imeStatusTv.setTextColor(0xFFA8C7FA);
        } else {
            imeStatusTv.setText("Enable “QuickSTT Keyboard” first using “Switch IME” above.");
            imeStatusTv.setTextColor(0xFFF28B82);
        }
    }

    private EditText addField(LinearLayout parent, String label, String hint,
                              int inputType, int imeAction, int minLines) {
        TextView lbl = new TextView(this);
        lbl.setText(label);
        lbl.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f);
        lbl.setTextColor(0xFF9EA3B0);
        lbl.setPadding(dp(2), dp(8), dp(2), dp(4));
        parent.addView(lbl);

        EditText et = new EditText(this);
        et.setHint(hint);
        et.setHintTextColor(0xFF626673);
        et.setTextColor(0xFFF1F3F9);
        et.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14.5f);
        et.setInputType(inputType);
        et.setImeOptions(imeAction | EditorInfo.IME_FLAG_NO_EXTRACT_UI);
        et.setMinLines(minLines);
        et.setGravity(minLines > 1 ? (Gravity.TOP | Gravity.START) : Gravity.CENTER_VERTICAL);
        et.setPadding(dp(14), dp(11), dp(14), dp(11));

        GradientDrawable bg = new GradientDrawable();
        bg.setColor(0xFF1A1C22);
        bg.setCornerRadius(dp(12));
        bg.setStroke(dp(1), 0xFF2D303A);
        et.setBackground(bg);

        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        lp.bottomMargin = dp(4);
        parent.addView(et, lp);
        return et;
    }

    private TextView pill(String text, int bgColor, int fgColor) {
        TextView tv = new TextView(this);
        tv.setText(text);
        tv.setGravity(Gravity.CENTER);
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f);
        tv.setTypeface(Typeface.create("sans-serif-medium", Typeface.BOLD));
        tv.setPadding(dp(14), dp(4), dp(14), dp(4));
        GradientDrawable bg = new GradientDrawable();
        bg.setColor(bgColor);
        bg.setCornerRadius(dp(18));
        tv.setBackground(bg);
        tv.setTextColor(fgColor);
        return tv;
    }

    private int dp(float v) {
        return Math.round(TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP, v, getResources().getDisplayMetrics()));
    }

    public static String launch(Context context) {
        try {
            Intent intent = new Intent(context, KeyboardPlaygroundActivity.class);
            intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            context.startActivity(intent);
            return "";
        } catch (Throwable t) {
            return "could not open playground (" + t.getClass().getSimpleName() + ")";
        }
    }
}
