package ai.quickstt.app;

import java.util.HashMap;
import java.util.Map;

/**
 * Multi-language keyboard layouts and long-press accent/alternate popup tables.
 *
 * <p>Covers all 14 Cohere Transcribe 2.0 languages plus Auto-detect and Hindi,
 * with authentic regional layouts: AZERTY (French), QWERTZ (German),
 * QWERTY+Ñ (Spanish), Greek, Arabic (RTL), and Hindi Devanagari.
 */
public final class KeyboardLayouts {

    private KeyboardLayouts() {
    }

    public static final String[] NUMBER_ROW = {"1", "2", "3", "4", "5", "6", "7", "8", "9", "0"};

    public static final String[][] SYMBOLS_1 = {
            {"1", "2", "3", "4", "5", "6", "7", "8", "9", "0"},
            {"@", "#", "$", "_", "&", "-", "+", "(", ")", "/"},
            {"*", "\"", "'", ":", ";", "!", "?"}
    };

    public static final String[][] SYMBOLS_2 = {
            {"~", "`", "|", "•", "√", "π", "÷", "×", "§", "Δ"},
            {"£", "€", "¥", "¢", "^", "°", "=", "{", "}", "\\"},
            {"%", "©", "®", "™", "✓", "[", "]"}
    };

    public static final String[][] NUMPAD = {
            {"1", "2", "3", "-"},
            {"4", "5", "6", ","},
            {"7", "8", "9", "."},
            {"*", "0", "#", "+"}
    };

    private static final String[][] QWERTY = {
            {"q", "w", "e", "r", "t", "y", "u", "i", "o", "p"},
            {"a", "s", "d", "f", "g", "h", "j", "k", "l"},
            {"z", "x", "c", "v", "b", "n", "m"}
    };

    private static final String[][] QWERTY_ES = {
            {"q", "w", "e", "r", "t", "y", "u", "i", "o", "p"},
            {"a", "s", "d", "f", "g", "h", "j", "k", "l", "ñ"},
            {"z", "x", "c", "v", "b", "n", "m"}
    };

    private static final String[][] AZERTY_FR = {
            {"a", "z", "e", "r", "t", "y", "u", "i", "o", "p"},
            {"q", "s", "d", "f", "g", "h", "j", "k", "l", "m"},
            {"w", "x", "c", "v", "b", "n"}
    };

    private static final String[][] QWERTZ_DE = {
            {"q", "w", "e", "r", "t", "z", "u", "i", "o", "p"},
            {"a", "s", "d", "f", "g", "h", "j", "k", "l"},
            {"y", "x", "c", "v", "b", "n", "m"}
    };

    private static final String[][] GREEK_EL = {
            {"ς", "ε", "ρ", "τ", "υ", "θ", "ι", "ο", "π"},
            {"α", "σ", "δ", "φ", "γ", "η", "ξ", "κ", "λ"},
            {"ζ", "χ", "ψ", "ω", "β", "ν", "μ"}
    };

    private static final String[][] ARABIC_AR = {
            {"ض", "ص", "ث", "ق", "ف", "غ", "ع", "ه", "خ", "ح", "ج"},
            {"ش", "س", "ي", "ب", "ل", "ا", "ت", "ن", "م", "ك", "ط"},
            {"ئ", "ء", "ؤ", "ر", "لا", "ى", "ة", "و", "ز", "ظ"}
    };

    private static final String[][] HINDI_HI = {
            {"अ", "आ", "इ", "ई", "उ", "ऊ", "ए", "ऐ", "ओ", "औ"},
            {"क", "ख", "ग", "घ", "च", "छ", "ज", "झ", "ट", "ठ"},
            {"त", "थ", "द", "ध", "न", "प", "फ", "ब", "भ", "म"},
            {"य", "र", "ल", "व", "श", "ष", "स", "ह", "ा", "ि"}
    };

    /** Language catalog matching Cohere Transcribe 2.0 + Auto-detect + Hindi. */
    public static final String[][] LANGUAGES = {
            {"auto", "Auto", "Auto-detect"},
            {"en", "EN", "English"},
            {"es", "ES", "Español"},
            {"fr", "FR", "Français"},
            {"de", "DE", "Deutsch"},
            {"it", "IT", "Italiano"},
            {"pt", "PT", "Português"},
            {"nl", "NL", "Nederlands"},
            {"pl", "PL", "Polski"},
            {"el", "EL", "Ελληνικά"},
            {"vi", "VI", "Tiếng Việt"},
            {"ar", "AR", "العربية"},
            {"zh", "ZH", "中文 (Voice/Pinyin)"},
            {"ja", "JA", "日本語 (Voice/Romaji)"},
            {"ko", "KO", "한국어 (Voice/Latin)"},
            {"hi", "HI", "हिन्दी"}
    };

    public static String[][] alphaRows(String lang) {
        if (lang == null) {
            return QWERTY;
        }
        switch (lang) {
            case "es": return QWERTY_ES;
            case "fr": return AZERTY_FR;
            case "de": return QWERTZ_DE;
            case "el": return GREEK_EL;
            case "ar": return ARABIC_AR;
            case "hi": return HINDI_HI;
            default:   return QWERTY;
        }
    }

    public static boolean isRtl(String lang) {
        return "ar".equals(lang);
    }

    public static boolean isCasedScript(String lang) {
        return !"ar".equals(lang) && !"hi".equals(lang);
    }

    /** True for languages whose letter keys map directly to offline Latin suggestions. */
    public static boolean supportsLatinSuggestions(String lang) {
        return lang == null || "auto".equals(lang) || "en".equals(lang)
                || "es".equals(lang) || "fr".equals(lang) || "de".equals(lang)
                || "it".equals(lang) || "pt".equals(lang) || "nl".equals(lang)
                || "pl".equals(lang) || "vi".equals(lang);
    }

    public static String shortBadge(String lang) {
        if (lang == null || lang.isEmpty()) {
            return "EN";
        }
        for (String[] row : LANGUAGES) {
            if (row[0].equals(lang)) {
                return row[1];
            }
        }
        return lang.toUpperCase();
    }

    public static String displayName(String lang) {
        if (lang == null || lang.isEmpty() || "auto".equals(lang)) {
            return "Auto · EN";
        }
        for (String[] row : LANGUAGES) {
            if (row[0].equals(lang)) {
                return row[2];
            }
        }
        return lang.toUpperCase();
    }

    public static String spacebarLabel(String lang, String modelShort) {
        String langLabel = displayName(lang);
        if (modelShort == null || modelShort.isEmpty()) {
            return langLabel;
        }
        return langLabel + " · " + modelShort;
    }

    public static String commaKey(String lang) {
        return "ar".equals(lang) ? "،" : ",";
    }

    public static String periodKey(String lang) {
        return "hi".equals(lang) ? "।" : ".";
    }

    private static final Map<String, String[]> ALTS = new HashMap<>();
    private static final Map<String, String> TOP_HINTS = new HashMap<>();

    static {
        // Top-row number hints
        TOP_HINTS.put("q", "1");
        TOP_HINTS.put("w", "2");
        TOP_HINTS.put("e", "3");
        TOP_HINTS.put("r", "4");
        TOP_HINTS.put("t", "5");
        TOP_HINTS.put("y", "6");
        TOP_HINTS.put("u", "7");
        TOP_HINTS.put("i", "8");
        TOP_HINTS.put("o", "9");
        TOP_HINTS.put("p", "0");
        TOP_HINTS.put("z", "6"); // DE QWERTZ
        TOP_HINTS.put("a", "1"); // FR AZERTY

        // Accents & alternates
        ALTS.put("a", new String[]{"à", "á", "â", "ä", "ã", "å", "æ", "ā", "ă", "ą"});
        ALTS.put("c", new String[]{"ç", "ć", "č"});
        ALTS.put("d", new String[]{"đ", "ď"});
        ALTS.put("e", new String[]{"è", "é", "ê", "ë", "ē", "ė", "ę", "ě"});
        ALTS.put("g", new String[]{"ğ", "ġ"});
        ALTS.put("i", new String[]{"ì", "í", "î", "ï", "ī", "į"});
        ALTS.put("l", new String[]{"ł"});
        ALTS.put("n", new String[]{"ñ", "ń", "ň"});
        ALTS.put("o", new String[]{"ò", "ó", "ô", "ö", "õ", "ø", "œ", "ō", "ơ"});
        ALTS.put("r", new String[]{"ř"});
        ALTS.put("s", new String[]{"ß", "ś", "š", "ş"});
        ALTS.put("t", new String[]{"ť", "þ"});
        ALTS.put("u", new String[]{"ù", "ú", "û", "ü", "ū", "ů", "ư"});
        ALTS.put("y", new String[]{"ý", "ÿ"});
        ALTS.put("z", new String[]{"ż", "ź", "ž"});

        // Greek tonos
        ALTS.put("α", new String[]{"ά"});
        ALTS.put("ε", new String[]{"έ"});
        ALTS.put("η", new String[]{"ή"});
        ALTS.put("ι", new String[]{"ί", "ϊ", "ΐ"});
        ALTS.put("ο", new String[]{"ό"});
        ALTS.put("υ", new String[]{"ύ", "ϋ", "ΰ"});
        ALTS.put("ω", new String[]{"ώ"});

        // Arabic variants
        ALTS.put("ا", new String[]{"أ", "إ", "آ", "ٱ"});
        ALTS.put("ه", new String[]{"ة"});
        ALTS.put("ي", new String[]{"ى", "ئ"});
        ALTS.put("و", new String[]{"ؤ"});
        ALTS.put("د", new String[]{"ذ"});
        ALTS.put("ت", new String[]{"ث"});
        ALTS.put("ك", new String[]{"گ", "ک"});
        ALTS.put("ب", new String[]{"پ"});
        ALTS.put("ج", new String[]{"چ"});

        // Hindi vowel matras & variants
        ALTS.put("ा", new String[]{"ि", "ी", "ु", "ू", "े", "ै", "ो", "ौ", "्", "ं", "ः", "ँ"});
        ALTS.put("क", new String[]{"क़", "क्ष"});
        ALTS.put("ज", new String[]{"ज़", "ज्ञ"});
        ALTS.put("द", new String[]{"ड", "ढ", "ड़", "ढ़"});
        ALTS.put("न", new String[]{"ण", "ञ", "ङ"});

        // Punctuation & symbols
        ALTS.put(".", new String[]{",", "?", "!", "'", "\"", ":", ";", "-", "@", "/", "#", "…"});
        ALTS.put(",", new String[]{"'", ";", ":", "!", "?", "—", "(", ")"});
        ALTS.put("،", new String[]{"؛", "؟", "!", ".", "—"});
        ALTS.put("।", new String[]{",", "?", "!", "'", "…", ";"});
        ALTS.put("?", new String[]{"¿", "؟"});
        ALTS.put("!", new String[]{"¡"});
        ALTS.put("-", new String[]{"–", "—", "_", "•"});
        ALTS.put("$", new String[]{"€", "£", "¥", "₹", "¢", "₱", "₩"});
        ALTS.put("'", new String[]{"\"", "‘", "’", "‹", "›"});
        ALTS.put("\"", new String[]{"“", "”", "«", "»"});
        ALTS.put("0", new String[]{"+"});
        ALTS.put("1", new String[]{"½", "⅓", "¼", "¹"});
        ALTS.put("2", new String[]{"⅔", "²"});
        ALTS.put("3", new String[]{"¾", "³"});
        ALTS.put("=", new String[]{"≠", "≈", "≤", "≥", "∞"});
        ALTS.put("*", new String[]{"†", "‡", "★"});
    }

    /** Small corner hint drawn on top-row letter keys when the number row is hidden. */
    public static String topHint(String key, String lang, boolean numberRowShown) {
        if (numberRowShown || key == null || key.length() != 1) {
            return null;
        }
        String low = key.toLowerCase();
        if ("fr".equals(lang) && "a".equals(low)) return "1";
        if ("fr".equals(lang) && "z".equals(low)) return "2";
        if ("de".equals(lang) && "z".equals(low)) return "6";
        if ("de".equals(lang) && "y".equals(low)) return null;
        if ("el".equals(lang) || "ar".equals(lang) || "hi".equals(lang)) {
            return null;
        }
        return TOP_HINTS.get(low);
    }

    /** Alternate characters shown on long-press (preserves shift case for letters). */
    public static String[] longPressAlternates(String key, String lang, boolean upper, boolean includeTopDigit) {
        if (key == null || key.isEmpty()) {
            return null;
        }
        String low = key.toLowerCase();
        String[] base = ALTS.get(low);
        // Prioritize language-specific accents first
        if ("vi".equals(lang)) {
            if ("a".equals(low)) base = new String[]{"ă", "â", "à", "á", "ả", "ã", "ạ"};
            else if ("d".equals(low)) base = new String[]{"đ"};
            else if ("e".equals(low)) base = new String[]{"ê", "è", "é", "ẻ", "ẽ", "ẹ"};
            else if ("o".equals(low)) base = new String[]{"ô", "ơ", "ò", "ó", "ỏ", "õ", "ọ"};
            else if ("u".equals(low)) base = new String[]{"ư", "ù", "ú", "ủ", "ũ", "ụ"};
        } else if ("de".equals(lang)) {
            if ("a".equals(low)) base = new String[]{"ä", "à", "á", "â", "ã", "å"};
            else if ("o".equals(low)) base = new String[]{"ö", "ò", "ó", "ô", "õ", "ø"};
            else if ("u".equals(low)) base = new String[]{"ü", "ù", "ú", "û", "ū"};
            else if ("s".equals(low)) base = new String[]{"ß", "ś", "š"};
        } else if ("pl".equals(lang)) {
            if ("a".equals(low)) base = new String[]{"ą", "à", "á", "ä"};
            else if ("c".equals(low)) base = new String[]{"ć", "ç", "č"};
            else if ("e".equals(low)) base = new String[]{"ę", "è", "é", "ë"};
            else if ("l".equals(low)) base = new String[]{"ł"};
            else if ("n".equals(low)) base = new String[]{"ń", "ñ"};
            else if ("o".equals(low)) base = new String[]{"ó", "ò", "ô", "ö"};
            else if ("s".equals(low)) base = new String[]{"ś", "š", "ß"};
            else if ("z".equals(low)) base = new String[]{"ż", "ź", "ž"};
        } else if ("pt".equals(lang)) {
            if ("a".equals(low)) base = new String[]{"ã", "á", "à", "â", "ä"};
            else if ("o".equals(low)) base = new String[]{"õ", "ó", "ô", "ò", "ö"};
            else if ("c".equals(low)) base = new String[]{"ç"};
        } else if ("es".equals(lang)) {
            if ("n".equals(low)) base = new String[]{"ñ", "ń"};
            else if ("a".equals(low)) base = new String[]{"á", "à", "ä", "â"};
            else if ("e".equals(low)) base = new String[]{"é", "è", "ë", "ê"};
            else if ("i".equals(low)) base = new String[]{"í", "ì", "ï", "î"};
            else if ("o".equals(low)) base = new String[]{"ó", "ò", "ö", "ô"};
            else if ("u".equals(low)) base = new String[]{"ú", "ü", "ù", "û"};
        }

        String digit = includeTopDigit ? topHint(low, lang, false) : null;
        if (base == null && digit == null) {
            return null;
        }
        int len = (digit != null ? 1 : 0) + (base != null ? base.length : 0);
        String[] out = new String[len];
        int p = 0;
        if (digit != null) {
            out[p++] = digit;
        }
        if (base != null) {
            for (String s : base) {
                out[p++] = upper ? s.toUpperCase() : s;
            }
        }
        return out;
    }

    /** Formats a key label according to shift state and language script. */
    public static String applyCase(String raw, String lang, boolean upper) {
        if (!upper || raw == null || !isCasedScript(lang)) {
            return raw;
        }
        if ("el".equals(lang) && "ς".equals(raw)) {
            return "Σ";
        }
        return raw.toUpperCase();
    }
}
