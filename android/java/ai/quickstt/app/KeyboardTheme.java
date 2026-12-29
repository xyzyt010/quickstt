package ai.quickstt.app;

/**
 * Color palettes for the QuickSTT keyboard.
 *
 * <p>Default is {@link #GBOARD_DARK}, matching Gboard's Material 3 dynamic-dark
 * slate aesthetic (rounded elevated key surfaces, soft pill spacebar, crisp
 * periwinkle-blue action/mic accent).
 */
public final class KeyboardTheme {

    public final String id;
    public final String label;
    public final boolean light;

    public final int bg;
    public final int toolbarBg;
    public final int keyBg;
    public final int keyPressedBg;
    public final int fnKeyBg;
    public final int fnKeyPressedBg;
    public final int spacebarBg;
    public final int keyShadow;
    public final int keyBorder;
    public final int keyText;
    public final int keySubText;
    public final int accent;
    public final int accentPressed;
    public final int accentText;
    public final int accentSoft;
    public final int toolbarIcon;
    public final int divider;
    public final int chipBg;
    public final int chipActiveBg;
    public final int chipActiveText;
    public final int danger;
    public final int dangerSoft;
    public final int success;
    public final int popupBg;
    public final int popupBorder;
    public final int glideTrail;

    private KeyboardTheme(
            String id,
            String label,
            boolean light,
            int bg,
            int toolbarBg,
            int keyBg,
            int keyPressedBg,
            int fnKeyBg,
            int fnKeyPressedBg,
            int spacebarBg,
            int keyShadow,
            int keyBorder,
            int keyText,
            int keySubText,
            int accent,
            int accentPressed,
            int accentText,
            int accentSoft,
            int toolbarIcon,
            int divider,
            int chipBg,
            int chipActiveBg,
            int chipActiveText,
            int danger,
            int dangerSoft,
            int success,
            int popupBg,
            int popupBorder,
            int glideTrail) {
        this.id = id;
        this.label = label;
        this.light = light;
        this.bg = bg;
        this.toolbarBg = toolbarBg;
        this.keyBg = keyBg;
        this.keyPressedBg = keyPressedBg;
        this.fnKeyBg = fnKeyBg;
        this.fnKeyPressedBg = fnKeyPressedBg;
        this.spacebarBg = spacebarBg;
        this.keyShadow = keyShadow;
        this.keyBorder = keyBorder;
        this.keyText = keyText;
        this.keySubText = keySubText;
        this.accent = accent;
        this.accentPressed = accentPressed;
        this.accentText = accentText;
        this.accentSoft = accentSoft;
        this.toolbarIcon = toolbarIcon;
        this.divider = divider;
        this.chipBg = chipBg;
        this.chipActiveBg = chipActiveBg;
        this.chipActiveText = chipActiveText;
        this.danger = danger;
        this.dangerSoft = dangerSoft;
        this.success = success;
        this.popupBg = popupBg;
        this.popupBorder = popupBorder;
        this.glideTrail = glideTrail;
    }

    /** Gboard Material You Dark (default). */
    public static final KeyboardTheme GBOARD_DARK = new KeyboardTheme(
            "gboard_dark",
            "Gboard Dark",
            false,
            0xFF1B1C20, // keyboard background
            0xFF1F2026, // toolbar strip
            0xFF33353D, // letter key surface
            0xFF4A4D58, // pressed key
            0xFF26282F, // shift/backspace/symbols key
            0xFF3A3D47, // pressed fn key
            0xFF3B3D46, // spacebar pill
            0x55000000, // key bottom shadow
            0x00000000, // borderless Gboard Material keys
            0xFFF1F3F9, // primary glyph text
            0xFF9EA3B0, // hint / secondary text
            0xFFA8C7FA, // Material You blue accent (Enter/Send/Active)
            0xFF7CACF8, // accent pressed
            0xFF062E6F, // icon/text on accent
            0x29A8C7FA, // soft accent highlight
            0xFFD8DBE4, // toolbar icons
            0x24FFFFFF, // subtle divider
            0xFF2B2D35, // chip surface
            0xFF2E4366, // active chip fill
            0xFFD3E3FD, // active chip text
            0xFFF28B82, // recording / delete red
            0x2BF28B82, // soft red fill
            0xFF81C995, // RAM active / success green
            0xFF3E414B, // key popup bubble
            0x28FFFFFF, // popup border
            0xCCA8C7FA  // glide trail
    );

    /** Gboard Material Light. */
    public static final KeyboardTheme GBOARD_LIGHT = new KeyboardTheme(
            "gboard_light",
            "Gboard Light",
            true,
            0xFFEAEEF3, // background
            0xFFF2F5F9, // toolbar
            0xFFFFFFFF, // letter key
            0xFFDDE3EC, // pressed key
            0xFFD6DCE5, // fn key
            0xFFC2CAD6, // fn key pressed
            0xFFFFFFFF, // spacebar
            0x2A1F2328, // key shadow
            0x00000000, // borderless
            0xFF1F2328, // text
            0xFF5F6368, // secondary
            0xFF1A73E8, // Google blue accent
            0xFF1557B0, // accent pressed
            0xFFFFFFFF, // on-accent
            0x1F1A73E8, // soft accent
            0xFF3C4043, // toolbar icon
            0x1E000000, // divider
            0xFFDCE2EB, // chip bg
            0xFFD2E3FC, // active chip
            0xFF174EA6, // active chip text
            0xFFD93025, // red
            0x1FD93025, // soft red
            0xFF1E8E3E, // green
            0xFFFFFFFF, // popup
            0x22000000, // popup border
            0xBF1A73E8  // glide trail
    );

    /** Pure AMOLED Black Monochrome (QuickSTT signature dark). */
    public static final KeyboardTheme AMOLED = new KeyboardTheme(
            "amoled",
            "AMOLED Black",
            false,
            0xFF000000,
            0xFF09090A,
            0xFF1A1A1D,
            0xFF2F2F34,
            0xFF101012,
            0xFF242428,
            0xFF202024,
            0x66000000,
            0xFF2B2B30,
            0xFFF5F5F7,
            0xFF8E8E93,
            0xFFF5F5F7,
            0xFFD4D4D8,
            0xFF000000,
            0x26FFFFFF,
            0xFFE5E5EA,
            0x26FFFFFF,
            0xFF161618,
            0xFFF5F5F7,
            0xFF000000,
            0xFFEF4444,
            0x2EEF4444,
            0xFF4ADE80,
            0xFF26262A,
            0x44FFFFFF,
            0xCCFFFFFF
    );

    /** Material Slate Teal/Mint. */
    public static final KeyboardTheme SLATE = new KeyboardTheme(
            "slate",
            "Slate Mint",
            false,
            0xFF121820,
            0xFF161D27,
            0xFF222C3A,
            0xFF314054,
            0xFF1A222E,
            0xFF293545,
            0xFF283444,
            0x55000000,
            0x00000000,
            0xFFE6EDF5,
            0xFF8D9CB0,
            0xFF6DD5B0,
            0xFF4CC49A,
            0xFF04261B,
            0x286DD5B0,
            0xFFC8D3E0,
            0x24FFFFFF,
            0xFF1E2734,
            0xFF1F473E,
            0xFF9BEED0,
            0xFFFF7B72,
            0x2BFF7B72,
            0xFF6DD5B0,
            0xFF2E3B4D,
            0x30FFFFFF,
            0xCC6DD5B0
    );

    public static final KeyboardTheme[] ALL = {
            GBOARD_DARK, GBOARD_LIGHT, AMOLED, SLATE
    };

    public static KeyboardTheme byId(String id) {
        if (id != null) {
            for (KeyboardTheme t : ALL) {
                if (t.id.equals(id)) {
                    return t;
                }
            }
        }
        return GBOARD_DARK;
    }

    public static KeyboardTheme nextAfter(String id) {
        for (int i = 0; i < ALL.length; i++) {
            if (ALL[i].id.equals(id)) {
                return ALL[(i + 1) % ALL.length];
            }
        }
        return GBOARD_DARK;
    }
}
