package ai.quickstt.app;

import android.content.Context;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.ScrollView;
import android.widget.TextView;

import org.json.JSONArray;
import org.json.JSONObject;

/**
 * In-keyboard STT Model Switcher &amp; Downloader panel.
 *
 * <p>Allows switching between installed local models (including Cohere
 * Transcribe 2.0 Nano &amp; 2B), downloading/cancelling models with real byte
 * progress, offloading RAM, and picking connected Cloud API models — all
 * without ever leaving the active app.
 */
public final class ModelSheetView extends LinearLayout {

    public interface Listener {
        void onBack();
        void onSelectLocal(int index);
        void onDownloadLocal(int index);
        void onCancelDownload();
        void onUnload();
        void onSelectApi(String provider, String model);
        void onOpenAppModels();
    }

    private final Listener listener;
    private final LinearLayout listLayout;
    private final TextView headerTitle;
    private final TextView ramBadge;
    private final TextView backBtn;
    private final TextView manageBtn;
    private final TextView unloadBtn;
    private KeyboardTheme theme = KeyboardTheme.GBOARD_DARK;
    private String lastJson = "";
    private ScrollView scrollView;

    public ModelSheetView(Context context, Listener listener) {
        super(context);
        this.listener = listener;
        setOrientation(LinearLayout.VERTICAL);

        // Header bar
        LinearLayout header = new LinearLayout(context);
        header.setOrientation(LinearLayout.HORIZONTAL);
        header.setGravity(Gravity.CENTER_VERTICAL);
        header.setPadding(dp(10), dp(6), dp(10), dp(6));

        backBtn = makePill(context, "← Keys");
        backBtn.setOnClickListener(new OnClickListener() {
            @Override public void onClick(View v) { listener.onBack(); }
        });
        header.addView(backBtn, new LayoutParams(LayoutParams.WRAP_CONTENT, dp(32)));

        headerTitle = new TextView(context);
        headerTitle.setText("Speech Models");
        headerTitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f);
        headerTitle.setTypeface(Typeface.create("sans-serif-medium", Typeface.BOLD));
        headerTitle.setPadding(dp(10), 0, dp(6), 0);
        LayoutParams titleLp = new LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f);
        header.addView(headerTitle, titleLp);

        ramBadge = new TextView(context);
        ramBadge.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10.5f);
        ramBadge.setPadding(dp(8), dp(4), dp(8), dp(4));
        header.addView(ramBadge, new LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT));

        unloadBtn = makePill(context, "Free RAM");
        unloadBtn.setOnClickListener(new OnClickListener() {
            @Override public void onClick(View v) { listener.onUnload(); }
        });
        LayoutParams ulp = new LayoutParams(LayoutParams.WRAP_CONTENT, dp(30));
        ulp.leftMargin = dp(6);
        header.addView(unloadBtn, ulp);

        manageBtn = makePill(context, "App");
        manageBtn.setOnClickListener(new OnClickListener() {
            @Override public void onClick(View v) { listener.onOpenAppModels(); }
        });
        LayoutParams mlp = new LayoutParams(LayoutParams.WRAP_CONTENT, dp(30));
        mlp.leftMargin = dp(6);
        header.addView(manageBtn, mlp);

        addView(header, new LayoutParams(LayoutParams.MATCH_PARENT, dp(44)));

        scrollView = new ScrollView(context);
        scrollView.setVerticalScrollBarEnabled(false);
        listLayout = new LinearLayout(context);
        listLayout.setOrientation(LinearLayout.VERTICAL);
        listLayout.setPadding(dp(10), dp(2), dp(10), dp(10));
        scrollView.addView(listLayout, new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT));
        addView(scrollView, new LayoutParams(LayoutParams.MATCH_PARENT, dp(224)));
    }

    public void setTheme(KeyboardTheme theme) {
        this.theme = theme != null ? theme : KeyboardTheme.GBOARD_DARK;
        setBackgroundColor(this.theme.bg);
        headerTitle.setTextColor(this.theme.keyText);
        stylePill(backBtn, this.theme.chipBg, this.theme.keyText);
        stylePill(unloadBtn, this.theme.chipBg, this.theme.keySubText);
        stylePill(manageBtn, this.theme.chipBg, this.theme.keyText);
        if (!lastJson.isEmpty()) {
            renderCatalog(lastJson);
        }
    }

    public void renderCatalog(String jsonStr) {
        if (jsonStr == null || jsonStr.isEmpty()) {
            return;
        }
        lastJson = jsonStr;
        final int keepScrollY = scrollView != null ? scrollView.getScrollY() : 0;
        listLayout.removeAllViews();
        Context ctx = getContext();
        try {
            JSONObject root = new JSONObject(jsonStr);
            int selectedLocal = root.optInt("selected_model", 0);
            boolean usingApi = root.optBoolean("using_api", false);
            String apiProvider = root.optString("api_provider", "");
            String apiModel = root.optString("api_model", "");
            boolean anyLoaded = root.optBoolean("model_loaded", false);
            String loadedName = root.optString("loaded_short", "");
            boolean anyDownloading = root.optBoolean("any_downloading", false);

            if (anyLoaded) {
                ramBadge.setText("RAM: " + loadedName);
                stylePill(ramBadge, theme.accentSoft, theme.success);
                unloadBtn.setVisibility(VISIBLE);
            } else {
                ramBadge.setText("RAM free");
                stylePill(ramBadge, theme.chipBg, theme.keySubText);
                unloadBtn.setVisibility(GONE);
            }

            JSONArray models = root.optJSONArray("models");
            if (models != null) {
                for (int i = 0; i < models.length(); i++) {
                    JSONObject m = models.getJSONObject(i);
                    final int idx = m.optInt("index", i);
                    String name = m.optString("name", "");
                    String size = m.optString("size", "");
                    String badge = m.optString("badge", "");
                    boolean installed = m.optBoolean("installed", false);
                    boolean downloading = m.optBoolean("downloading", false);
                    double progress = m.optDouble("progress", 0.0);
                    String dlInfo = m.optString("download_info", "");
                    String errMsg = m.optString("error", "");
                    boolean loaded = m.optBoolean("loaded", false);
                    int ramHint = m.optInt("ram_hint_mb", 0);
                    boolean isActive = !usingApi && (idx == selectedLocal);

                    LinearLayout card = new LinearLayout(ctx);
                    card.setOrientation(LinearLayout.VERTICAL);
                    card.setPadding(dp(12), dp(9), dp(12), dp(9));
                    GradientDrawable cbg = new GradientDrawable();
                    cbg.setColor(isActive ? theme.chipActiveBg : theme.keyBg);
                    cbg.setCornerRadius(dp(12));
                    if (isActive) {
                        cbg.setStroke(dp(1), theme.accent);
                    }
                    card.setBackground(cbg);

                    LinearLayout row = new LinearLayout(ctx);
                    row.setOrientation(LinearLayout.HORIZONTAL);
                    row.setGravity(Gravity.CENTER_VERTICAL);

                    LinearLayout infoCol = new LinearLayout(ctx);
                    infoCol.setOrientation(LinearLayout.VERTICAL);

                    LinearLayout nameLine = new LinearLayout(ctx);
                    nameLine.setOrientation(LinearLayout.HORIZONTAL);
                    nameLine.setGravity(Gravity.CENTER_VERTICAL);

                    TextView nameTv = new TextView(ctx);
                    nameTv.setText(name);
                    nameTv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.8f);
                    nameTv.setTypeface(Typeface.create("sans-serif-medium", Typeface.BOLD));
                    nameTv.setTextColor(isActive ? theme.chipActiveText : theme.keyText);
                    nameLine.addView(nameTv);

                    if (!badge.isEmpty()) {
                        TextView bTv = new TextView(ctx);
                        bTv.setText(badge);
                        bTv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 8.8f);
                        bTv.setTypeface(Typeface.create("sans-serif-medium", Typeface.BOLD));
                        bTv.setPadding(dp(5), dp(1.5f), dp(5), dp(1.5f));
                        stylePill(bTv, theme.accentSoft, theme.accent);
                        LayoutParams blp = new LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT);
                        blp.leftMargin = dp(6);
                        nameLine.addView(bTv, blp);
                    }
                    infoCol.addView(nameLine);

                    String sub = size + (loaded ? " · In RAM" : (installed ? " · Ready offline" : " · Downloadable"));
                    if (ramHint >= 2000 && !installed) {
                        sub += " · Needs ~" + (ramHint / 1000) + "GB RAM";
                    }
                    TextView subTv = new TextView(ctx);
                    subTv.setText(sub);
                    subTv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10.5f);
                    subTv.setTextColor(loaded ? theme.success : theme.keySubText);
                    infoCol.addView(subTv);

                    row.addView(infoCol, new LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f));

                    if (downloading) {
                        TextView cancel = makePill(ctx, "Cancel");
                        stylePill(cancel, theme.dangerSoft, theme.danger);
                        cancel.setOnClickListener(new OnClickListener() {
                            @Override public void onClick(View v) { listener.onCancelDownload(); }
                        });
                        row.addView(cancel, new LayoutParams(LayoutParams.WRAP_CONTENT, dp(32)));
                    } else if (installed) {
                        TextView btn = makePill(ctx, isActive ? "Active" : "Use");
                        stylePill(btn, isActive ? theme.accent : theme.chipBg,
                                isActive ? theme.accentText : theme.keyText);
                        if (!isActive) {
                            btn.setOnClickListener(new OnClickListener() {
                                @Override public void onClick(View v) { listener.onSelectLocal(idx); }
                            });
                        }
                        row.addView(btn, new LayoutParams(LayoutParams.WRAP_CONTENT, dp(32)));
                    } else {
                        TextView btn = makePill(ctx, "Get · " + size);
                        stylePill(btn, anyDownloading ? theme.fnKeyBg : theme.accent,
                                anyDownloading ? theme.keySubText : theme.accentText);
                        btn.setEnabled(!anyDownloading);
                        btn.setOnClickListener(new OnClickListener() {
                            @Override public void onClick(View v) { listener.onDownloadLocal(idx); }
                        });
                        row.addView(btn, new LayoutParams(LayoutParams.WRAP_CONTENT, dp(32)));
                    }

                    card.addView(row);

                    if (!downloading && !installed && !errMsg.isEmpty()) {
                        TextView eTv = new TextView(ctx);
                        eTv.setText(errMsg);
                        eTv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10f);
                        eTv.setTextColor(theme.danger);
                        eTv.setPadding(dp(2), dp(5), 0, 0);
                        card.addView(eTv);
                    }

                    if (downloading) {
                        ProgressBar pb = new ProgressBar(ctx, null, android.R.attr.progressBarStyleHorizontal);
                        pb.setMax(100);
                        pb.setProgress((int) Math.round(progress * 100.0));
                        LayoutParams pblp = new LayoutParams(LayoutParams.MATCH_PARENT, dp(8));
                        pblp.topMargin = dp(6);
                        card.addView(pb, pblp);

                        if (!dlInfo.isEmpty()) {
                            TextView dTv = new TextView(ctx);
                            dTv.setText(dlInfo);
                            dTv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10f);
                            dTv.setTextColor(theme.accent);
                            card.addView(dTv);
                        }
                    }

                    LayoutParams clp = new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT);
                    clp.bottomMargin = dp(6);
                    listLayout.addView(card, clp);
                }
            }

            // Connected cloud API models (if any)
            JSONArray apis = root.optJSONArray("apis");
            if (apis != null && apis.length() > 0) {
                TextView sep = new TextView(ctx);
                sep.setText("Cloud API");
                sep.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f);
                sep.setTextColor(theme.keySubText);
                sep.setPadding(dp(4), dp(6), 0, dp(4));
                listLayout.addView(sep);

                for (int i = 0; i < apis.length(); i++) {
                    JSONObject a = apis.getJSONObject(i);
                    final String prov = a.optString("provider", "");
                    final String provName = a.optString("provider_name", prov);
                    final String mid = a.optString("model", "");
                    boolean isActive = usingApi && prov.equals(apiProvider) && mid.equals(apiModel);

                    LinearLayout row = new LinearLayout(ctx);
                    row.setOrientation(LinearLayout.HORIZONTAL);
                    row.setGravity(Gravity.CENTER_VERTICAL);
                    row.setPadding(dp(12), dp(8), dp(12), dp(8));
                    GradientDrawable cbg = new GradientDrawable();
                    cbg.setColor(isActive ? theme.chipActiveBg : theme.keyBg);
                    cbg.setCornerRadius(dp(12));
                    row.setBackground(cbg);

                    TextView label = new TextView(ctx);
                    label.setText(provName + " · " + mid);
                    label.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f);
                    label.setTextColor(isActive ? theme.chipActiveText : theme.keyText);
                    row.addView(label, new LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f));

                    TextView btn = makePill(ctx, isActive ? "Active" : "Use");
                    stylePill(btn, isActive ? theme.accent : theme.chipBg,
                            isActive ? theme.accentText : theme.keyText);
                    btn.setOnClickListener(new OnClickListener() {
                        @Override public void onClick(View v) { listener.onSelectApi(prov, mid); }
                    });
                    row.addView(btn, new LayoutParams(LayoutParams.WRAP_CONTENT, dp(30)));

                    LayoutParams clp = new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT);
                    clp.bottomMargin = dp(6);
                    listLayout.addView(row, clp);
                }
            }
        } catch (Throwable t) {
            TextView err = new TextView(ctx);
            err.setText("Could not load model list");
            err.setTextColor(theme.keySubText);
            listLayout.addView(err);
        }
        if (scrollView != null) {
            scrollView.post(new Runnable() {
                @Override public void run() { scrollView.scrollTo(0, keepScrollY); }
            });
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
