package ai.quickstt.app;

import android.content.Context;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.text.TextUtils;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import java.util.List;

/**
 * In-keyboard Clipboard Manager panel (Gboard-style).
 */
public final class ClipboardPanelView extends LinearLayout {

    public interface Listener {
        void onBack();
        void onPaste(String text);
        void onChanged();
    }

    private final Listener listener;
    private final LinearLayout list;
    private final TextView title;
    private final TextView backBtn;
    private final TextView clearBtn;
    private KeyboardTheme theme = KeyboardTheme.GBOARD_DARK;

    public ClipboardPanelView(Context context, Listener listener) {
        super(context);
        this.listener = listener;
        setOrientation(VERTICAL);

        LinearLayout header = new LinearLayout(context);
        header.setOrientation(HORIZONTAL);
        header.setGravity(Gravity.CENTER_VERTICAL);
        header.setPadding(dp(10), dp(6), dp(10), dp(6));

        backBtn = makePill(context, "← Keys");
        backBtn.setOnClickListener(new OnClickListener() {
            @Override public void onClick(View v) { listener.onBack(); }
        });
        header.addView(backBtn, new LayoutParams(LayoutParams.WRAP_CONTENT, dp(32)));

        title = new TextView(context);
        title.setText("Clipboard");
        title.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f);
        title.setTypeface(Typeface.create("sans-serif-medium", Typeface.BOLD));
        title.setPadding(dp(10), 0, dp(6), 0);
        header.addView(title, new LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f));

        clearBtn = makePill(context, "Clear");
        clearBtn.setOnClickListener(new OnClickListener() {
            @Override public void onClick(View v) {
                ClipboardStore.clearUnpinned();
                refresh();
                listener.onChanged();
            }
        });
        header.addView(clearBtn, new LayoutParams(LayoutParams.WRAP_CONTENT, dp(30)));

        addView(header, new LayoutParams(LayoutParams.MATCH_PARENT, dp(44)));

        ScrollView scroll = new ScrollView(context);
        scroll.setVerticalScrollBarEnabled(false);
        list = new LinearLayout(context);
        list.setOrientation(VERTICAL);
        list.setPadding(dp(10), dp(2), dp(10), dp(10));
        scroll.addView(list, new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT));
        addView(scroll, new LayoutParams(LayoutParams.MATCH_PARENT, dp(224)));
    }

    public void setTheme(KeyboardTheme theme) {
        this.theme = theme != null ? theme : KeyboardTheme.GBOARD_DARK;
        setBackgroundColor(this.theme.bg);
        title.setTextColor(this.theme.keyText);
        stylePill(backBtn, this.theme.chipBg, this.theme.keyText);
        stylePill(clearBtn, this.theme.chipBg, this.theme.keySubText);
        refresh();
    }

    public void refresh() {
        list.removeAllViews();
        Context ctx = getContext();
        List<ClipboardStore.ClipItem> items = ClipboardStore.snapshot();
        if (items.isEmpty()) {
            TextView empty = new TextView(ctx);
            empty.setText("Copied text will appear here.\nPasswords and sensitive clips are never stored.");
            empty.setGravity(Gravity.CENTER);
            empty.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f);
            empty.setTextColor(theme.keySubText);
            empty.setPadding(dp(16), dp(52), dp(16), dp(52));
            list.addView(empty, new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT));
            return;
        }
        for (final ClipboardStore.ClipItem item : items) {
            LinearLayout card = new LinearLayout(ctx);
            card.setOrientation(HORIZONTAL);
            card.setGravity(Gravity.CENTER_VERTICAL);
            card.setPadding(dp(12), dp(10), dp(8), dp(10));
            GradientDrawable bg = new GradientDrawable();
            bg.setColor(item.pinned ? theme.chipActiveBg : theme.keyBg);
            bg.setCornerRadius(dp(12));
            card.setBackground(bg);

            TextView tv = new TextView(ctx);
            tv.setText(item.text);
            tv.setMaxLines(2);
            tv.setEllipsize(TextUtils.TruncateAt.END);
            tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.8f);
            tv.setTextColor(item.pinned ? theme.chipActiveText : theme.keyText);
            tv.setOnClickListener(new OnClickListener() {
                @Override public void onClick(View v) { listener.onPaste(item.text); }
            });
            card.addView(tv, new LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f));

            TextView pin = new TextView(ctx);
            pin.setText(item.pinned ? "📌" : "📍");
            pin.setGravity(Gravity.CENTER);
            pin.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f);
            pin.setAlpha(item.pinned ? 1f : 0.45f);
            pin.setOnClickListener(new OnClickListener() {
                @Override public void onClick(View v) {
                    ClipboardStore.togglePin(item.id);
                    refresh();
                }
            });
            card.addView(pin, new LayoutParams(dp(34), dp(34)));

            TextView del = new TextView(ctx);
            del.setText("✕");
            del.setGravity(Gravity.CENTER);
            del.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13f);
            del.setTextColor(theme.keySubText);
            del.setOnClickListener(new OnClickListener() {
                @Override public void onClick(View v) {
                    ClipboardStore.delete(item.id);
                    refresh();
                }
            });
            card.addView(del, new LayoutParams(dp(32), dp(34)));

            LayoutParams lp = new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT);
            lp.bottomMargin = dp(6);
            list.addView(card, lp);
        }
    }

    private TextView makePill(Context ctx, String text) {
        TextView tv = new TextView(ctx);
        tv.setText(text);
        tv.setGravity(Gravity.CENTER);
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f);
        tv.setTypeface(Typeface.create("sans-serif-medium", Typeface.BOLD));
        tv.setPadding(dp(11), dp(4), dp(11), dp(4));
        return tv;
    }

    private void stylePill(TextView tv, int bgColor, int textColor) {
        GradientDrawable bg = new GradientDrawable();
        bg.setColor(bgColor);
        bg.setCornerRadius(dp(16));
        tv.setBackground(bg);
        tv.setTextColor(textColor);
    }

    private int dp(float v) {
        return Math.round(TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP, v, getResources().getDisplayMetrics()));
    }
}
