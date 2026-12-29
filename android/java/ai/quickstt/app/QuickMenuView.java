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
 * In-keyboard Gboard-style Quick Settings / Tools Grid menu.
 */
public final class QuickMenuView extends LinearLayout {

    public interface Listener {
        void onBack();
        void onOpenModels();
        void onOpenLanguages();
        void onCycleTheme();
        void onToggleNumberRow();
        void onToggleOneHanded();
        void onToggleGlide();
        void onToggleSuggestions();
        void onToggleHaptics();
        void onCycleHeight();
        void onSwitchIme();
        void onOpenApp();
    }

    private final Listener listener;
    private final LinearLayout grid;
    private final TextView title;
    private final TextView backBtn;
    private KeyboardTheme theme = KeyboardTheme.GBOARD_DARK;

    public QuickMenuView(Context context, Listener listener) {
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
        title.setText("Keyboard Controls");
        title.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f);
        title.setTypeface(Typeface.create("sans-serif-medium", Typeface.BOLD));
        title.setPadding(dp(10), 0, 0, 0);
        header.addView(title, new LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f));
        addView(header, new LayoutParams(LayoutParams.MATCH_PARENT, dp(44)));

        ScrollView scroll = new ScrollView(context);
        scroll.setVerticalScrollBarEnabled(false);
        grid = new LinearLayout(context);
        grid.setOrientation(VERTICAL);
        grid.setPadding(dp(8), dp(2), dp(8), dp(10));
        scroll.addView(grid, new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT));
        addView(scroll, new LayoutParams(LayoutParams.MATCH_PARENT, dp(224)));
    }

    public void render(
            KeyboardTheme theme,
            String modelShort,
            String langBadge,
            boolean numberRow,
            String oneHanded,
            boolean glide,
            boolean suggestions,
            boolean haptics,
            String heightMode) {
        this.theme = theme != null ? theme : KeyboardTheme.GBOARD_DARK;
        setBackgroundColor(this.theme.bg);
        title.setTextColor(this.theme.keyText);
        GradientDrawable bp = new GradientDrawable();
        bp.setColor(this.theme.chipBg);
        bp.setCornerRadius(dp(16));
        backBtn.setBackground(bp);
        backBtn.setTextColor(this.theme.keyText);

        grid.removeAllViews();

        String[][] tiles = {
                {"🧠", "STT Model", modelShort, "models"},
                {"🌐", "Language", langBadge, "lang"},
                {"🎨", "Theme", this.theme.label.replace("Gboard ", ""), "theme"},
                {"123", "Number row", numberRow ? "On" : "Off", "numrow"},
                {"✋", "One-handed", "off".equals(oneHanded) ? "Off" : oneHanded.toUpperCase(), "onehand"},
                {"〰", "Glide typing", glide ? "On" : "Off", "glide"},
                {"✨", "Suggestions", suggestions ? "On" : "Off", "suggest"},
                {"↕", "Height", capitalize(heightMode), "height"},
                {"📳", "Haptics", haptics ? "On" : "Off", "haptics"},
                {"⌨", "Switch IME", "System", "ime"},
                {"⚙", "QuickSTT App", "Settings", "app"},
        };

        int cols = 3;
        LinearLayout row = null;
        for (int i = 0; i < tiles.length; i++) {
            if (i % cols == 0) {
                row = new LinearLayout(getContext());
                row.setOrientation(HORIZONTAL);
                LayoutParams rlp = new LayoutParams(LayoutParams.MATCH_PARENT, dp(68));
                rlp.bottomMargin = dp(6);
                grid.addView(row, rlp);
            }
            final String[] t = tiles[i];
            LinearLayout card = new LinearLayout(getContext());
            card.setOrientation(VERTICAL);
            card.setGravity(Gravity.CENTER);
            card.setPadding(dp(4), dp(6), dp(4), dp(6));

            boolean active = "On".equals(t[2]) || ("onehand".equals(t[3]) && !"off".equals(oneHanded));
            GradientDrawable cbg = new GradientDrawable();
            cbg.setColor(active ? this.theme.chipActiveBg : this.theme.keyBg);
            cbg.setCornerRadius(dp(12));
            card.setBackground(cbg);

            TextView ico = new TextView(getContext());
            ico.setText(t[0]);
            ico.setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f);
            ico.setGravity(Gravity.CENTER);
            ico.setTextColor(active ? this.theme.chipActiveText : this.theme.keyText);
            card.addView(ico);

            TextView label = new TextView(getContext());
            label.setText(t[1]);
            label.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10.5f);
            label.setTypeface(Typeface.create("sans-serif-medium", Typeface.BOLD));
            label.setGravity(Gravity.CENTER);
            label.setTextColor(active ? this.theme.chipActiveText : this.theme.keyText);
            card.addView(label);

            TextView sub = new TextView(getContext());
            sub.setText(t[2]);
            sub.setTextSize(TypedValue.COMPLEX_UNIT_SP, 9.5f);
            sub.setGravity(Gravity.CENTER);
            sub.setTextColor(active ? this.theme.accent : this.theme.keySubText);
            card.addView(sub);

            card.setOnClickListener(new OnClickListener() {
                @Override public void onClick(View v) {
                    switch (t[3]) {
                        case "models": listener.onOpenModels(); break;
                        case "lang": listener.onOpenLanguages(); break;
                        case "theme": listener.onCycleTheme(); break;
                        case "numrow": listener.onToggleNumberRow(); break;
                        case "onehand": listener.onToggleOneHanded(); break;
                        case "glide": listener.onToggleGlide(); break;
                        case "suggest": listener.onToggleSuggestions(); break;
                        case "height": listener.onCycleHeight(); break;
                        case "haptics": listener.onToggleHaptics(); break;
                        case "ime": listener.onSwitchIme(); break;
                        case "app": listener.onOpenApp(); break;
                        default: break;
                    }
                }
            });

            LayoutParams clp = new LayoutParams(0, LayoutParams.MATCH_PARENT, 1f);
            clp.leftMargin = dp(3);
            clp.rightMargin = dp(3);
            row.addView(card, clp);
        }
        int rem = tiles.length % cols;
        if (rem != 0 && row != null) {
            for (int j = rem; j < cols; j++) {
                LayoutParams sp = new LayoutParams(0, LayoutParams.MATCH_PARENT, 1f);
                sp.leftMargin = dp(3);
                sp.rightMargin = dp(3);
                row.addView(new View(getContext()), sp);
            }
        }
    }

    private static String capitalize(String s) {
        if (s == null || s.isEmpty()) return "Normal";
        return Character.toUpperCase(s.charAt(0)) + s.substring(1);
    }

    private int dp(float v) {
        return Math.round(TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP, v, getResources().getDisplayMetrics()));
    }
}
