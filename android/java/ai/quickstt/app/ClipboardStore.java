package ai.quickstt.app;

import android.content.ClipData;
import android.content.ClipDescription;
import android.content.ClipboardManager;
import android.content.Context;
import android.os.Build;
import android.os.PersistableBundle;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

/**
 * In-keyboard clipboard manager (Gboard-style).
 *
 * <p>Stores recent non-sensitive text clips in memory, supports pinning,
 * one-tap paste, individual delete, and clear-unpinned. Never captures
 * clips marked {@code EXTRA_IS_SENSITIVE} (Android 13+) or when a password
 * or incognito field is currently active.
 */
public final class ClipboardStore {

    public static final class ClipItem {
        public final long id;
        public final String text;
        public boolean pinned;

        ClipItem(long id, String text, boolean pinned) {
            this.id = id;
            this.text = text;
            this.pinned = pinned;
        }
    }

    private static final int MAX_ITEMS = 25;
    private static final int MAX_CLIP_LEN = 4000;

    private static final List<ClipItem> ITEMS = new ArrayList<>();
    private static long nextId = 1L;
    private static boolean listenerAttached = false;
    private static volatile boolean suppressNextCapture = false;

    private ClipboardStore() {
    }

    public static synchronized void attach(final Context context) {
        if (listenerAttached || context == null) {
            return;
        }
        try {
            final ClipboardManager cm = (ClipboardManager)
                    context.getApplicationContext().getSystemService(Context.CLIPBOARD_SERVICE);
            if (cm == null) {
                return;
            }
            listenerAttached = true;
            cm.addPrimaryClipChangedListener(new ClipboardManager.OnPrimaryClipChangedListener() {
                @Override
                public void onPrimaryClipChanged() {
                    if (suppressNextCapture) {
                        suppressNextCapture = false;
                        return;
                    }
                    if (QuickSttInputMethodService.isCurrentFieldSensitive()) {
                        return;
                    }
                    captureCurrent(cm);
                }
            });
            captureCurrent(cm);
        } catch (Throwable ignored) {
        }
    }

    /** Call before programmatically copying sensitive text so it isn't recorded. */
    public static void skipNextCapture() {
        suppressNextCapture = true;
    }

    private static void captureCurrent(ClipboardManager cm) {
        try {
            ClipData clip = cm.getPrimaryClip();
            if (clip == null || clip.getItemCount() == 0) {
                return;
            }
            ClipDescription desc = clip.getDescription();
            if (desc != null && Build.VERSION.SDK_INT >= 33) {
                PersistableBundle extras = desc.getExtras();
                if (extras != null && extras.getBoolean(ClipDescription.EXTRA_IS_SENSITIVE, false)) {
                    return;
                }
            }
            CharSequence cs = clip.getItemAt(0).getText();
            if (cs == null) {
                return;
            }
            String text = cs.toString().trim();
            if (text.isEmpty()) {
                return;
            }
            if (text.length() > MAX_CLIP_LEN) {
                text = text.substring(0, MAX_CLIP_LEN);
            }
            add(text);
        } catch (Throwable ignored) {
        }
    }

    public static synchronized void add(String text) {
        if (text == null || text.trim().isEmpty()) {
            return;
        }
        String clean = text.trim();
        for (int i = 0; i < ITEMS.size(); i++) {
            ClipItem item = ITEMS.get(i);
            if (item.text.equals(clean)) {
                boolean wasPinned = item.pinned;
                ITEMS.remove(i);
                ITEMS.add(0, new ClipItem(item.id, clean, wasPinned));
                sortPinnedFirst();
                return;
            }
        }
        ITEMS.add(0, new ClipItem(nextId++, clean, false));
        sortPinnedFirst();
        while (ITEMS.size() > MAX_ITEMS) {
            int dropIdx = -1;
            for (int i = ITEMS.size() - 1; i >= 0; i--) {
                if (!ITEMS.get(i).pinned) {
                    dropIdx = i;
                    break;
                }
            }
            if (dropIdx >= 0) {
                ITEMS.remove(dropIdx);
            } else {
                break;
            }
        }
    }

    public static synchronized List<ClipItem> snapshot() {
        List<ClipItem> out = new ArrayList<>(ITEMS.size());
        for (ClipItem item : ITEMS) {
            out.add(new ClipItem(item.id, item.text, item.pinned));
        }
        return Collections.unmodifiableList(out);
    }

    public static synchronized void togglePin(long id) {
        for (ClipItem item : ITEMS) {
            if (item.id == id) {
                item.pinned = !item.pinned;
                break;
            }
        }
        sortPinnedFirst();
    }

    public static synchronized void delete(long id) {
        for (int i = 0; i < ITEMS.size(); i++) {
            if (ITEMS.get(i).id == id) {
                ITEMS.remove(i);
                return;
            }
        }
    }

    public static synchronized void clearUnpinned() {
        for (int i = ITEMS.size() - 1; i >= 0; i--) {
            if (!ITEMS.get(i).pinned) {
                ITEMS.remove(i);
            }
        }
    }

    private static void sortPinnedFirst() {
        List<ClipItem> pinned = new ArrayList<>();
        List<ClipItem> rest = new ArrayList<>();
        for (ClipItem item : ITEMS) {
            if (item.pinned) pinned.add(item);
            else rest.add(item);
        }
        ITEMS.clear();
        ITEMS.addAll(pinned);
        ITEMS.addAll(rest);
    }
}
