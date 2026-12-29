package ai.quickstt.app;

import android.content.Context;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

/**
 * In-keyboard Language Picker covering all 14 Cohere Transcribe 2.0 languages,
 * Auto-detect, and Hindi (changes BOTH keyboard layout and STT language hint).
 */
public final class LanguagePickerView extends LinearLayout {

    public interface Listener {
        void onBack();
        void onPickLanguage(String code);
    }

    private final Listener listener;
    private final LinearLayout list;
    private final TextView title;
    private final TextView backBtn;

    public LanguagePickerView(Context context, Listener listener) {
        super(context);
        this.listener = listener;
        setOrientation(VERTICAL);

        LinearLayout header = new LinearLayout(context);
        header.setOrientation(HORIZONTAL);
        header.setGravity(Gravity.CENTER_VERTICAL);
        header.setPadding(dp(10), dp(6), dp(10), dp(6));

        backBtn = new TextView(context);
        backBtn.setText("← Keys");
        backBtn.setGravity(Gravity.CENTER);
        backBtn.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f);
        backBtn.setTypeface(Typeface.create("sans-serif-medium", Typeface.BOLD));
        backBtn.setPadding(dp(11), dp(4), dp(11), dp(4));
        backBtn.setOnClickListener(new OnClickListener() {
            @Override public void onClick(View v) { listener.onBack(); }
        });
        header.addView(backBtn, new LayoutParams(LayoutParams.WRAP_CONTENT, dp(32)));

        title = new TextView(context);
        title.setText("Language (Layout + STT)");
        title.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13.5f);
        title.setTypeface(Typeface.create("sans-serif-medium", Typeface.BOLD));
        title.setPadding(dp(10), 0, 0, 0);
        header.addView(title, new LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f));
        addView(header, new LayoutParams(LayoutParams.MATCH_PARENT, dp(44)));

        ScrollView scroll = new ScrollView(context);
        scroll.setVerticalScrollBarEnabled(false);
        list = new LinearLayout(context);
        list.setOrientation(VERTICAL);
        list.setPadding(dp(8), dp(2), dp(8), dp(10));
        scroll.addView(list, new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT));
        addView(scroll, new LayoutParams(LayoutParams.MATCH_PARENT, dp(224)));
    }

    public void render(KeyboardTheme theme, String activeLang) {
        KeyboardTheme t = theme != null ? theme : KeyboardTheme.GBOARD_DARK;
        setBackgroundColor(t.bg);
        title.setTextColor(t.keyText);
        GradientDrawable bp = new GradientDrawable();
        bp.setColor(t.chipBg);
        bp.setCornerRadius(dp(16));
        backBtn.setBackground(bp);
        backBtn.setTextColor(t.keyText);

        list.removeAllViews();
        int cols = 2;
        LinearLayout row = null;
        for (int i = 0; i < KeyboardLayouts.LANGUAGES.length; i++) {
            if (i % cols == 0) {
                row = new LinearLayout(getContext());
                row.setOrientation(HORIZONTAL);
                LayoutParams rlp = new LayoutParams(LayoutParams.MATCH_PARENT, dp(44));
                rlp.bottomMargin = dp(6);
                list.addView(row, rlp);
            }
            final String code = KeyboardLayouts.LANGUAGES[i][0];
            String badge = KeyboardLayouts.LANGUAGES[i][1];
            String name = KeyboardLayouts.LANGUAGES[i][2];
            boolean sel = code.equals(activeLang);

            LinearLayout chip = new LinearLayout(getContext());
            chip.setOrientation(HORIZONTAL);
            chip.setGravity(Gravity.CENTER_VERTICAL);
            chip.setPadding(dp(12), dp(4), dp(10), dp(4));
            GradientDrawable cbg = new GradientDrawable();
            cbg.setColor(sel ? t.chipActiveBg : t.keyBg);
            cbg.setCornerRadius(dp(12));
            if (sel) cbg.setStroke(dp(1), t.accent);
            chip.setBackground(cbg);

            TextView codeTv = new TextView(getContext());
            codeTv.setText(badge);
            codeTv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10.5f);
            codeTv.setTypeface(Typeface.create("sans-serif-medium", Typeface.BOLD));
            codeTv.setTextColor(sel ? t.accent : t.keySubText);
            codeTv.setMinWidth(dp(34));
            chip.addView(codeTv);

            TextView nameTv = new TextView(getContext());
            nameTv.setText(name);
            nameTv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f);
            nameTv.setTextColor(sel ? t.chipActiveText : t.keyText);
            chip.addView(nameTv, new LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f));

            if (sel) {
                TextView chk = new TextView(getContext());
                chk.setText("✓");
                chk.setTextColor(t.accent);
                chk.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13f);
                chip.addView(chk);
            }

            chip.setOnClickListener(new OnClickListener() {
                @Override public void onClick(View v) { listener.onPickLanguage(code); }
            });

            LayoutParams clp = new LayoutParams(0, LayoutParams.MATCH_PARENT, 1f);
            clp.leftMargin = dp(3);
            clp.rightMargin = dp(3);
            row.addView(chip, clp);
        }
        if (KeyboardLayouts.LANGUAGES.length % cols != 0 && row != null) {
            LayoutParams sp = new LayoutParams(0, LayoutParams.MATCH_PARENT, 1f);
            sp.leftMargin = dp(3);
            sp.rightMargin = dp(3);
            row.addView(new View(getContext()), sp);
        }
    }

    private int dp(float v) {
        return Math.round(TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP, v, getResources().getDisplayMetrics()));
    }
}
