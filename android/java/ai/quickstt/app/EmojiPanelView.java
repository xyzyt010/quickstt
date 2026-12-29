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
 * Gboard-style categorized Emoji Picker panel with Recent tab &amp; bottom ABC/⌫ bar.
 */
public final class EmojiPanelView extends LinearLayout {

    public interface Listener {
        void onEmoji(String emoji);
        void onBackspace();
        void onBack();
    }

    private final Listener listener;
    private final LinearLayout tabsRow;
    private final LinearLayout gridContainer;
    private final ScrollView scroll;
    private final TextView abcBtn;
    private final TextView delBtn;
    private int activeTab = 1; // Smileys default
    private KeyboardTheme theme = KeyboardTheme.GBOARD_DARK;

    public EmojiPanelView(Context context, Listener listener) {
        super(context);
        this.listener = listener;
        setOrientation(VERTICAL);

        // Category tab strip
        tabsRow = new LinearLayout(context);
        tabsRow.setOrientation(HORIZONTAL);
        tabsRow.setGravity(Gravity.CENTER_VERTICAL);
        tabsRow.setPadding(dp(4), dp(4), dp(4), dp(4));
        addView(tabsRow, new LayoutParams(LayoutParams.MATCH_PARENT, dp(38)));

        // Scrollable emoji grid
        scroll = new ScrollView(context);
        scroll.setVerticalScrollBarEnabled(false);
        gridContainer = new LinearLayout(context);
        gridContainer.setOrientation(VERTICAL);
        gridContainer.setPadding(dp(6), dp(2), dp(6), dp(6));
        scroll.addView(gridContainer, new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT));
        addView(scroll, new LayoutParams(LayoutParams.MATCH_PARENT, dp(188)));

        // Bottom strip: [ABC] ... [⌫]
        LinearLayout bottom = new LinearLayout(context);
        bottom.setOrientation(HORIZONTAL);
        bottom.setGravity(Gravity.CENTER_VERTICAL);
        bottom.setPadding(dp(10), dp(4), dp(10), dp(8));

        abcBtn = new TextView(context);
        abcBtn.setText("ABC");
        abcBtn.setGravity(Gravity.CENTER);
        abcBtn.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f);
        abcBtn.setTypeface(Typeface.create("sans-serif-medium", Typeface.BOLD));
        abcBtn.setOnClickListener(new OnClickListener() {
            @Override public void onClick(View v) { listener.onBack(); }
        });
        bottom.addView(abcBtn, new LayoutParams(dp(58), dp(34)));

        View spacer = new View(context);
        bottom.addView(spacer, new LayoutParams(0, 1, 1f));

        delBtn = new TextView(context);
        delBtn.setText("⌫");
        delBtn.setGravity(Gravity.CENTER);
        delBtn.setTextSize(TypedValue.COMPLEX_UNIT_SP, 17f);
        delBtn.setOnClickListener(new OnClickListener() {
            @Override public void onClick(View v) { listener.onBackspace(); }
        });
        bottom.addView(delBtn, new LayoutParams(dp(54), dp(34)));

        addView(bottom, new LayoutParams(LayoutParams.MATCH_PARENT, dp(42)));
        rebuildTabs();
        rebuildGrid();
    }

    public void setTheme(KeyboardTheme theme) {
        this.theme = theme != null ? theme : KeyboardTheme.GBOARD_DARK;
        setBackgroundColor(this.theme.bg);
        styleBtn(abcBtn, this.theme.fnKeyBg, this.theme.keyText);
        styleBtn(delBtn, this.theme.fnKeyBg, this.theme.keyText);
        rebuildTabs();
        rebuildGrid();
    }

    public void refreshRecentIfActive() {
        if (activeTab == 0) {
            rebuildGrid();
        }
    }

    private void rebuildTabs() {
        tabsRow.removeAllViews();
        Context ctx = getContext();
        for (int i = 0; i < EmojiCatalog.TAB_ICONS.length; i++) {
            final int tabIdx = i;
            TextView tv = new TextView(ctx);
            tv.setText(EmojiCatalog.TAB_ICONS[i]);
            tv.setGravity(Gravity.CENTER);
            tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f);
            boolean sel = (i == activeTab);
            if (sel) {
                GradientDrawable bg = new GradientDrawable();
                bg.setColor(theme.accentSoft);
                bg.setCornerRadius(dp(10));
                tv.setBackground(bg);
            }
            tv.setAlpha(sel ? 1f : 0.65f);
            tv.setOnClickListener(new OnClickListener() {
                @Override public void onClick(View v) {
                    activeTab = tabIdx;
                    rebuildTabs();
                    rebuildGrid();
                    scroll.scrollTo(0, 0);
                }
            });
            tabsRow.addView(tv, new LayoutParams(0, dp(32), 1f));
        }
    }

    private void rebuildGrid() {
        gridContainer.removeAllViews();
        Context ctx = getContext();
        String[] emojis = EmojiCatalog.getCategory(ctx, activeTab);
        int cols = 8;
        LinearLayout row = null;
        for (int i = 0; i < emojis.length; i++) {
            if (i % cols == 0) {
                row = new LinearLayout(ctx);
                row.setOrientation(HORIZONTAL);
                gridContainer.addView(row, new LayoutParams(LayoutParams.MATCH_PARENT, dp(42)));
            }
            final String em = emojis[i];
            TextView tv = new TextView(ctx);
            tv.setText(em);
            tv.setGravity(Gravity.CENTER);
            tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 23f);
            tv.setOnClickListener(new OnClickListener() {
                @Override public void onClick(View v) {
                    EmojiCatalog.recordUsed(ctx, em);
                    listener.onEmoji(em);
                }
            });
            row.addView(tv, new LayoutParams(0, LayoutParams.MATCH_PARENT, 1f));
        }
        // Fill remaining slots so last row aligns cleanly
        int rem = emojis.length % cols;
        if (rem != 0 && row != null) {
            for (int j = rem; j < cols; j++) {
                row.addView(new View(ctx), new LayoutParams(0, LayoutParams.MATCH_PARENT, 1f));
            }
        }
    }

    private void styleBtn(TextView tv, int bgColor, int textColor) {
        GradientDrawable bg = new GradientDrawable();
        bg.setColor(bgColor);
        bg.setCornerRadius(dp(12));
        tv.setBackground(bg);
        tv.setTextColor(textColor);
    }

    private int dp(float v) {
        return Math.round(TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP, v, getResources().getDisplayMetrics()));
    }
}
