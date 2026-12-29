package ai.quickstt.app;

import android.content.Context;
import android.content.SharedPreferences;
import android.text.TextUtils;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

/**
 * Fast, dependency-free Unicode emoji catalog organized into Gboard-style tabs,
 * with persisted Recent Emojis history.
 */
public final class EmojiCatalog {

    private static final String PREFS = "quickstt_emoji";
    private static final String KEY_RECENT = "recent";
    private static final int MAX_RECENT = 32;

    public static final String[] TAB_ICONS = {
            "🕒", "😀", "👍", "❤️", "🐶", "🍕", "✈️", "💡", "✨"
    };

    public static final String[] TAB_NAMES = {
            "Recent", "Smileys", "Gestures", "Hearts", "Animals", "Food", "Travel", "Objects", "Symbols"
    };

    private static final String[][] CATEGORIES = {
            // 0: Recent (populated dynamically)
            {},
            // 1: Smileys
            {
                    "😀", "😃", "😄", "😁", "😆", "😅", "🤣", "😂",
                    "🙂", "🙃", "🫠", "😉", "😊", "😇", "🥰", "😍",
                    "🤩", "😘", "😗", "😚", "😙", "🥲", "😋", "😛",
                    "😜", "🤪", "😝", "🤑", "🤗", "🤭", "🫢", "🤫",
                    "🤔", "🫡", "🤐", "🤨", "😐", "😑", "😶", "😏",
                    "😒", "🙄", "😬", "😌", "😔", "😪", "🤤", "😴",
                    "😷", "🤒", "🤕", "🤢", "🤮", "🤧", "🥵", "🥶",
                    "🥴", "😵", "🤯", "🤠", "🥳", "🥸", "😎", "🤓",
                    "🧐", "😕", "🫤", "😟", "🙁", "😮", "😯", "😲",
                    "😳", "🥺", "🥹", "😦", "😧", "😨", "😰", "😥",
                    "😢", "😭", "😱", "😖", "😣", "😞", "😓", "😩",
                    "😫", "🥱", "😤", "😡", "😠", "🤬", "😈", "💀"
            },
            // 2: Gestures
            {
                    "👋", "🤚", "🖐️", "✋", "🖖", "🫱", "🫲", "👌",
                    "🤌", "🤏", "✌️", "🤞", "🫰", "🤟", "🤘", "🤙",
                    "👈", "👉", "👆", "👇", "☝️", "🫵", "👍", "👎",
                    "✊", "👊", "🤛", "🤜", "👏", "🙌", "🫶", "👐",
                    "🤲", "🤝", "🙏", "✍️", "💪", "🦾", "👀", "👁️",
                    "🧠", "🗣️", "🤷", "🤦", "🙋", "🙅", "🙆", "🙇"
            },
            // 3: Hearts & Mood
            {
                    "❤️", "🧡", "💛", "💚", "💙", "💜", "🖤", "🤍",
                    "🤎", "🩷", "🩵", "🩶", "💔", "❤️‍🔥", "❤️‍🩹", "❣️",
                    "💕", "💞", "💓", "💗", "💖", "💘", "💝", "💟",
                    "💌", "💋", "💯", "💢", "💥", "💫", "💦", "💨",
                    "🔥", "✨", "⭐", "🌟", "⚡", "🎉", "🎊", "🎈"
            },
            // 4: Animals & Nature
            {
                    "🐶", "🐱", "🐭", "🐹", "🐰", "🦊", "🐻", "🐼",
                    "🐨", "🐯", "🦁", "🐮", "🐷", "🐸", "🐵", "🙈",
                    "🙉", "🙊", "🐔", "🐧", "🐦", "🦅", "🦆", "🦉",
                    "🐝", "🦋", "🐢", "🐍", "🐙", "🐳", "🐬", "🦈",
                    "🌸", "🌹", "🌺", "🌻", "🌼", "🌷", "🌱", "🌲",
                    "🌳", "🍀", "🍁", "🍂", "🌈", "☀️", "🌙", "❄️"
            },
            // 5: Food & Drink
            {
                    "🍎", "🍊", "🍋", "🍌", "🍉", "🍇", "🍓", "🫐",
                    "🍒", "🍑", "🥭", "🍍", "🥥", "🥑", "🍅", "🌽",
                    "🍞", "🥐", "🥯", "🥞", "🧀", "🍳", "🥓", "🍔",
                    "🍟", "🍕", "🌭", "🥪", "🌮", "🌯", "🍜", "🍝",
                    "🍣", "🍱", "🍛", "🍚", "🍦", "🍩", "🍪", "🎂",
                    "🍰", "🍫", "🍿", "☕", "🍵", "🧋", "🍺", "🥂"
            },
            // 6: Travel & Places
            {
                    "🚗", "🚕", "🚙", "🚌", "🏎️", "🚑", "🚒", "🚲",
                    "🛵", "🏍️", "🚆", "🚇", "✈️", "🚀", "🛸", "🚢",
                    "⛵", "🗺️", "🧭", "🏔️", "🏖️", "🏜️", "🏝️", "🌋",
                    "🏠", "🏡", "🏢", "🏥", "🏫", "🏛️", "🌆", "🌃",
                    "🌉", "🗼", "🗽", "🎡", "⛺", "⛽", "🚦", "🌍"
            },
            // 7: Objects & Tech
            {
                    "📱", "📲", "💻", "🖥️", "⌨️", "🖱️", "🖨️", "💾",
                    "🔋", "🔌", "💡", "🔦", "📷", "🎥", "🎙️", "🎧",
                    "🎵", "🎶", "🔔", "📢", "⏰", "⌚", "📅", "📌",
                    "📎", "✏️", "📝", "📚", "📖", "🔍", "🔒", "🔑",
                    "🛠️", "⚙️", "💊", "🎁", "🏆", "🎯", "🎮", "🧩"
            },
            // 8: Symbols
            {
                    "✅", "✔️", "❌", "❎", "➕", "➖", "✖️", "➗",
                    "❓", "❗", "‼️", "⁉️", "⚠️", "🚫", "♻️", "ℹ️",
                    "⬆️", "⬇️", "⬅️", "➡️", "↗️", "↘️", "↙️", "↖️",
                    "🔄", "🔁", "▶️", "⏸️", "⏹️", "⏺️", "🔴", "🟠",
                    "🟡", "🟢", "🔵", "🟣", "⚫", "⚪", "💎", "🏁"
            }
    };

    private EmojiCatalog() {
    }

    public static String[] getCategory(Context context, int tabIndex) {
        if (tabIndex == 0) {
            List<String> recent = getRecent(context);
            if (recent.isEmpty()) {
                return Arrays.copyOf(CATEGORIES[1], 24);
            }
            return recent.toArray(new String[0]);
        }
        if (tabIndex >= 0 && tabIndex < CATEGORIES.length) {
            return CATEGORIES[tabIndex];
        }
        return CATEGORIES[1];
    }

    public static List<String> getRecent(Context context) {
        List<String> out = new ArrayList<>();
        if (context == null) {
            return out;
        }
        try {
            SharedPreferences sp = context.getApplicationContext()
                    .getSharedPreferences(PREFS, Context.MODE_PRIVATE);
            String raw = sp.getString(KEY_RECENT, "");
            if (!TextUtils.isEmpty(raw)) {
                String[] parts = raw.split("\t");
                for (String p : parts) {
                    if (!p.isEmpty()) {
                        out.add(p);
                    }
                }
            }
        } catch (Throwable ignored) {
        }
        return out;
    }

    public static void recordUsed(Context context, String emoji) {
        if (context == null || emoji == null || emoji.isEmpty()) {
            return;
        }
        try {
            List<String> list = getRecent(context);
            list.remove(emoji);
            list.add(0, emoji);
            while (list.size() > MAX_RECENT) {
                list.remove(list.size() - 1);
            }
            StringBuilder sb = new StringBuilder();
            for (int i = 0; i < list.size(); i++) {
                if (i > 0) sb.append('\t');
                sb.append(list.get(i));
            }
            context.getApplicationContext()
                    .getSharedPreferences(PREFS, Context.MODE_PRIVATE)
                    .edit()
                    .putString(KEY_RECENT, sb.toString())
                    .apply();
        } catch (Throwable ignored) {
        }
    }
}
