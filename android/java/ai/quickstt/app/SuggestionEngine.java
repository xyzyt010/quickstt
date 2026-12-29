package ai.quickstt.app;

import android.content.Context;

import java.io.BufferedReader;
import java.io.BufferedWriter;
import java.io.File;
import java.io.FileReader;
import java.io.FileWriter;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.Comparator;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;

/**
 * Lightweight offline word-suggestion, typo-correction, next-word prediction,
 * and glide-typing matcher (zero network, zero external dependencies).
 *
 * <p>Respects password/incognito editors: never learns words when sensitive.
 */
public final class SuggestionEngine {

    private static final int MAX_USER_WORDS = 600;

    /** Common English words ordered roughly by frequency (index 0 = highest). */
    private static final String[] EN_WORDS = {
            "the", "be", "to", "of", "and", "a", "in", "that", "have", "I",
            "it", "for", "not", "on", "with", "he", "as", "you", "do", "at",
            "this", "but", "his", "by", "from", "they", "we", "say", "her", "she",
            "or", "an", "will", "my", "one", "all", "would", "there", "their", "what",
            "so", "up", "out", "if", "about", "who", "get", "which", "go", "me",
            "when", "make", "can", "like", "time", "no", "just", "him", "know", "take",
            "people", "into", "year", "your", "good", "some", "could", "them", "see", "other",
            "than", "then", "now", "look", "only", "come", "its", "over", "think", "also",
            "back", "after", "use", "two", "how", "our", "work", "first", "well", "way",
            "even", "new", "want", "because", "any", "these", "give", "day", "most", "us",
            "is", "are", "was", "were", "been", "has", "had", "did", "done", "does",
            "am", "hello", "hi", "hey", "thanks", "thank", "please", "sorry", "yes", "yeah",
            "okay", "ok", "sure", "great", "awesome", "nice", "cool", "fine", "today", "tomorrow",
            "yesterday", "tonight", "morning", "afternoon", "evening", "night", "soon", "later", "always", "never",
            "maybe", "really", "actually", "probably", "definitely", "usually", "already", "still", "again", "before",
            "need", "help", "call", "text", "send", "message", "email", "meeting", "schedule", "check",
            "quick", "fast", "right", "left", "here", "where", "why", "much", "many", "very",
            "more", "less", "better", "best", "worse", "worst", "big", "small", "long", "short",
            "high", "low", "open", "close", "start", "stop", "run", "build", "make", "find",
            "keep", "let", "begin", "seem", "talk", "turn", "show", "hear", "play", "move",
            "live", "believe", "hold", "bring", "happen", "write", "provide", "sit", "stand", "lose",
            "pay", "meet", "include", "continue", "set", "learn", "change", "lead", "understand", "watch",
            "follow", "create", "speak", "read", "allow", "add", "spend", "grow", "walk", "win",
            "offer", "remember", "love", "consider", "appear", "buy", "wait", "serve", "die", "expect",
            "stay", "fall", "cut", "reach", "kill", "remain", "suggest", "raise", "pass", "sell",
            "require", "report", "decide", "pull", "phone", "app", "keyboard", "voice", "audio", "mic",
            "speech", "model", "download", "update", "install", "settings", "language", "theme", "dark", "light",
            "home", "house", "room", "city", "world", "life", "hand", "part", "child", "eye",
            "woman", "man", "place", "week", "case", "point", "company", "number", "group", "problem",
            "fact", "friend", "family", "money", "story", "office", "water", "food", "coffee", "lunch",
            "dinner", "breakfast", "happy", "ready", "busy", "tired", "sorry", "welcome", "please", "kind",
            "something", "anything", "everything", "nothing", "someone", "anyone", "everyone", "without", "through", "between",
            "during", "around", "against", "under", "along", "across", "behind", "beyond", "plus", "except",
            "while", "since", "until", "although", "though", "whether", "however", "therefore", "almost", "enough",
            "enough", "together", "sometimes", "often", "every", "each", "both", "few", "several", "such",
            "another", "own", "same", "next", "last", "little", "different", "important", "possible", "available",
            "special", "clear", "simple", "easy", "hard", "early", "late", "free", "full", "true",
            "false", "wrong", "old", "young", "pretty", "beautiful", "perfect", "amazing", "wonderful", "funny",
            "cool", "warm", "cold", "hot", "going", "coming", "doing", "making", "getting", "working",
            "looking", "trying", "using", "talking", "waiting", "running", "typing", "speaking", "listening", "loading",
            "trying", "thinking", "feeling", "seeing", "saying", "giving", "taking", "finding", "calling", "sending",
            "don't", "can't", "won't", "didn't", "isn't", "aren't", "wasn't", "weren't", "wouldn't", "couldn't",
            "shouldn't", "haven't", "hasn't", "hadn't", "I'm", "I've", "I'll", "I'd", "you're", "you've",
            "you'll", "we're", "we'll", "they're", "they'll", "it's", "that's", "there's", "what's", "who's",
            "let's", "here's", "where's", "didn't", "doesn't", "haven't", "gonna", "wanna", "gotta", "awesome",
            "Android", "Google", "Cohere", "Transcribe", "QuickSTT", "Whisper", "Parakeet", "Bluetooth", "Wi-Fi", "USB",
            "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday",
            "January", "February", "March", "April", "May", "June", "July", "August",
            "September", "October", "November", "December", "address", "already", "always", "answer", "anyone",
            "anywhere", "appear", "ask", "awesome", "baby", "bad", "beautiful", "because", "become", "bed",
            "been", "begin", "best", "better", "big", "black", "blue", "book", "both", "box",
            "boy", "break", "bring", "brother", "business", "buy", "car", "care", "carry", "catch",
            "cause", "center", "certain", "chance", "child", "choose", "class", "close", "color", "common",
            "complete", "computer", "control", "copy", "correct", "cost", "country", "couple", "course", "cover",
            "cut", "dark", "data", "deal", "dear", "deep", "design", "detail", "develop", "device",
            "different", "door", "doubt", "down", "dream", "drive", "drop", "earlier", "east", "eat",
            "education", "effect", "either", "else", "end", "energy", "enjoy", "enter", "error", "especially",
            "event", "ever", "exactly", "example", "excited", "expect", "experience", "explain", "face", "fair",
            "far", "father", "feel", "file", "fill", "final", "finally", "finish", "fire", "five",
            "focus", "forget", "form", "forward", "four", "front", "fun", "future", "game", "general",
            "girl", "glad", "glass", "gone", "google", "green", "ground", "grow", "guess", "guy",
            "hair", "half", "hang", "happy", "head", "health", "hear", "heart", "heavy", "hello",
            "history", "hit", "hope", "hospital", "hour", "huge", "hundred", "hurt", "idea", "image",
            "imagine", "important", "improve", "inside", "instead", "interest", "internet", "issue", "item", "job",
            "join", "keep", "key", "kid", "kitchen", "land", "large", "laugh", "law", "learn",
            "leave", "less", "letter", "level", "line", "link", "list", "local", "lock", "lost",
            "loud", "luck", "lucky", "machine", "main", "major", "market", "matter", "maybe", "mean",
            "memory", "mention", "middle", "might", "mile", "mind", "minute", "miss", "moment", "month",
            "more", "mother", "mouth", "movie", "music", "name", "near", "nearly", "news", "nice",
            "nine", "none", "normal", "north", "note", "notice", "number", "offer", "office", "often",
            "once", "online", "option", "order", "outside", "page", "pain", "paper", "parent", "park",
            "party", "past", "path", "pay", "peace", "perfect", "period", "person", "pick", "picture",
            "piece", "plan", "plant", "please", "plus", "pocket", "point", "poor", "popular", "position",
            "power", "practice", "prefer", "prepare", "present", "pretty", "price", "private", "probably", "process",
            "product", "program", "project", "promise", "protect", "public", "purpose", "push", "quality", "question",
            "quickly", "quiet", "quite", "rain", "rate", "rather", "reach", "ready", "real", "reason",
            "receive", "recent", "record", "red", "reduce", "refresh", "region", "release", "remind", "remove",
            "repeat", "reply", "report", "request", "respect", "rest", "result", "return", "review", "road",
            "rock", "roll", "safe", "save", "school", "screen", "search", "second", "secret", "section",
            "secure", "sense", "serious", "server", "service", "seven", "share", "ship", "shoe", "shop",
            "should", "shoulder", "show", "side", "sign", "signal", "silence", "silent", "silver", "similar",
            "simple", "single", "sister", "six", "size", "sleep", "slow", "smile", "smoke", "snow",
            "social", "soft", "sound", "source", "south", "space", "speed", "spend", "sport", "spot",
            "spring", "square", "staff", "stage", "star", "state", "station", "step", "store", "storm",
            "straight", "street", "strong", "student", "study", "stuff", "style", "subject", "success", "sudden",
            "summer", "sun", "support", "surprise", "sweet", "switch", "system", "table", "task", "team",
            "tell", "ten", "term", "test", "text", "third", "thousand", "three", "throw", "ticket",
            "together", "tool", "top", "total", "touch", "town", "track", "trade", "train", "travel",
            "tree", "trip", "trouble", "truck", "trust", "truth", "try", "twenty", "twice", "type",
            "uncle", "unit", "unless", "upload", "upon", "useful", "user", "usual", "value", "video",
            "view", "visit", "wait", "wake", "wall", "warm", "wash", "waste", "wear", "weather",
            "website", "weekend", "weight", "west", "wheel", "where", "white", "whole", "wide", "wife",
            "window", "winter", "wish", "wonder", "wood", "word", "worry", "worth", "write", "wrong",
            "year", "yellow", "yes", "yet", "zero", "zone"
    };

    private static final String[] MULTILANG_COMMON = {
            // Spanish
            "hola", "gracias", "por", "favor", "buenos", "dias", "como", "estas", "muy", "bien",
            "que", "para", "con", "pero", "tambien", "mañana", "ahora", "aquí", "donde", "todo",
            // French
            "bonjour", "merci", "beaucoup", "oui", "non", "pour", "avec", "dans", "mais", "tres",
            "bien", "comment", "allez", "vous", "demain", "aujourd'hui", "encore", "toujours",
            // German
            "hallo", "danke", "bitte", "guten", "morgen", "abend", "und", "oder", "nicht", "aber",
            "sehr", "gut", "heute", "morgen", "immer", "schon", "jetzt", "hier", "warum",
            // Italian / Portuguese / Dutch / Polish / Vietnamese
            "ciao", "grazie", "prego", "buongiorno", "come", "stai", "molto", "bene", "oggi",
            "olá", "obrigado", "obrigada", "tudo", "bem", "bom", "dia", "muito", "agora",
            "hallo", "bedankt", "alsjeblieft", "goed", "vandaag", "morgen", "altijd",
            "cześć", "dziękuję", "proszę", "bardzo", "dobrze", "dzisiaj", "jutro",
            "xin", "chào", "cảm", "ơn", "không", "rất", "tốt", "hôm", "nay"
    };

    private static final Map<String, String[]> NEXT_WORDS = new HashMap<>();
    private static final Map<String, String> TYPO_FIXES = new HashMap<>();
    private static final List<String> ALL_WORDS = new ArrayList<>();
    private static final Set<String> KNOWN_LOW = new HashSet<>();
    private static final Map<String, Integer> BASE_SCORE = new HashMap<>();
    private static final Map<String, Integer> USER_FREQ = new HashMap<>();
    private static boolean userLoaded = false;

    static {
        int rank = 1000;
        for (String w : EN_WORDS) {
            String low = w.toLowerCase(Locale.ROOT);
            if (KNOWN_LOW.add(low)) {
                ALL_WORDS.add(w);
                BASE_SCORE.put(low, rank);
            }
            if (rank > 50) rank -= 1;
        }
        int mRank = 180;
        for (String w : MULTILANG_COMMON) {
            String low = w.toLowerCase(Locale.ROOT);
            if (KNOWN_LOW.add(low)) {
                ALL_WORDS.add(w);
                BASE_SCORE.put(low, mRank);
            }
        }

        // Next-word predictions
        NEXT_WORDS.put("i", new String[]{"am", "will", "have"});
        NEXT_WORDS.put("i'm", new String[]{"going", "not", "here"});
        NEXT_WORDS.put("thank", new String[]{"you", "you!", "god"});
        NEXT_WORDS.put("thanks", new String[]{"for", "a", "so"});
        NEXT_WORDS.put("how", new String[]{"are", "is", "much"});
        NEXT_WORDS.put("are", new String[]{"you", "we", "they"});
        NEXT_WORDS.put("you", new String[]{"can", "are", "have"});
        NEXT_WORDS.put("can", new String[]{"you", "we", "I"});
        NEXT_WORDS.put("do", new String[]{"you", "not", "it"});
        NEXT_WORDS.put("what", new String[]{"is", "are", "do"});
        NEXT_WORDS.put("see", new String[]{"you", "it", "what"});
        NEXT_WORDS.put("good", new String[]{"morning", "night", "job"});
        NEXT_WORDS.put("have", new String[]{"a", "to", "been"});
        NEXT_WORDS.put("want", new String[]{"to", "a", "you"});
        NEXT_WORDS.put("need", new String[]{"to", "help", "a"});
        NEXT_WORDS.put("going", new String[]{"to", "home", "out"});
        NEXT_WORDS.put("on", new String[]{"the", "my", "it"});
        NEXT_WORDS.put("in", new String[]{"the", "a", "this"});
        NEXT_WORDS.put("to", new String[]{"the", "be", "you"});
        NEXT_WORDS.put("for", new String[]{"the", "you", "me"});
        NEXT_WORDS.put("this", new String[]{"is", "one", "will"});
        NEXT_WORDS.put("that", new String[]{"is", "would", "was"});
        NEXT_WORDS.put("let's", new String[]{"go", "do", "try"});
        NEXT_WORDS.put("please", new String[]{"send", "let", "check"});
        NEXT_WORDS.put("happy", new String[]{"to", "birthday", "new"});
        NEXT_WORDS.put("hi", new String[]{"there", "everyone", "how"});
        NEXT_WORDS.put("hey", new String[]{"there", "how", "what's"});
        NEXT_WORDS.put("hello", new String[]{"there", "everyone", "how"});

        // Common mobile typos
        TYPO_FIXES.put("teh", "the");
        TYPO_FIXES.put("adn", "and");
        TYPO_FIXES.put("taht", "that");
        TYPO_FIXES.put("wiht", "with");
        TYPO_FIXES.put("hte", "the");
        TYPO_FIXES.put("waht", "what");
        TYPO_FIXES.put("ahve", "have");
        TYPO_FIXES.put("recieve", "receive");
        TYPO_FIXES.put("seperate", "separate");
        TYPO_FIXES.put("definately", "definitely");
        TYPO_FIXES.put("occured", "occurred");
        TYPO_FIXES.put("untill", "until");
        TYPO_FIXES.put("becuase", "because");
        TYPO_FIXES.put("tommorow", "tomorrow");
        TYPO_FIXES.put("mesage", "message");
        TYPO_FIXES.put("im", "I'm");
        TYPO_FIXES.put("dont", "don't");
        TYPO_FIXES.put("cant", "can't");
        TYPO_FIXES.put("wont", "won't");
        TYPO_FIXES.put("didnt", "didn't");
        TYPO_FIXES.put("isnt", "isn't");
        TYPO_FIXES.put("arent", "aren't");
        TYPO_FIXES.put("wasnt", "wasn't");
        TYPO_FIXES.put("ive", "I've");
        TYPO_FIXES.put("youre", "you're");
        TYPO_FIXES.put("thats", "that's");
        TYPO_FIXES.put("thx", "thanks");
        TYPO_FIXES.put("pls", "please");
    }

    private SuggestionEngine() {
    }

    public static synchronized void ensureLoaded(Context context) {
        if (userLoaded || context == null) {
            return;
        }
        userLoaded = true;
        File f = dictFile(context);
        if (!f.isFile()) {
            return;
        }
        try (BufferedReader br = new BufferedReader(new FileReader(f))) {
            String line;
            while ((line = br.readLine()) != null) {
                int tab = line.indexOf('\t');
                if (tab > 0 && tab + 1 < line.length()) {
                    String word = line.substring(0, tab).trim();
                    int count = Integer.parseInt(line.substring(tab + 1).trim());
                    if (!word.isEmpty() && count > 0) {
                        USER_FREQ.put(word, count);
                    }
                }
            }
        } catch (Throwable ignored) {
        }
    }

    public static synchronized void learnWord(Context context, String word, boolean sensitive) {
        if (sensitive || context == null || word == null) {
            return;
        }
        String clean = word.trim();
        if (clean.length() < 2 || clean.length() > 36) {
            return;
        }
        for (int i = 0; i < clean.length(); i++) {
            char c = clean.charAt(i);
            if (!Character.isLetter(c) && c != '\'' && c != '-') {
                return;
            }
        }
        ensureLoaded(context);
        String key = clean.toLowerCase(Locale.ROOT);
        int next = USER_FREQ.containsKey(key) ? USER_FREQ.get(key) + 1 : 1;
        USER_FREQ.put(key, Math.min(next, 500));
        if (USER_FREQ.size() > MAX_USER_WORDS) {
            String minKey = null;
            int minVal = Integer.MAX_VALUE;
            for (Map.Entry<String, Integer> e : USER_FREQ.entrySet()) {
                if (e.getValue() < minVal) {
                    minVal = e.getValue();
                    minKey = e.getKey();
                }
            }
            if (minKey != null) {
                USER_FREQ.remove(minKey);
            }
        }
        persist(context);
    }

    private static void persist(Context context) {
        try {
            File f = dictFile(context);
            File parent = f.getParentFile();
            if (parent != null && !parent.isDirectory()) {
                parent.mkdirs();
            }
            try (BufferedWriter bw = new BufferedWriter(new FileWriter(f))) {
                for (Map.Entry<String, Integer> e : USER_FREQ.entrySet()) {
                    bw.write(e.getKey());
                    bw.write('\t');
                    bw.write(String.valueOf(e.getValue()));
                    bw.newLine();
                }
            }
        } catch (Throwable ignored) {
        }
    }

    private static File dictFile(Context context) {
        return new File(new File(context.getFilesDir(), "quickstt"), "user_dict.txt");
    }

    /**
     * Suggest up to 3 words in Gboard display order (strongest candidate centered).
     */
    public static synchronized List<String> suggestPrefix(Context context, String prefix, String prevWord) {
        ensureLoaded(context);
        if (prefix == null || prefix.isEmpty()) {
            if (prevWord != null && !prevWord.isEmpty()) {
                String[] next = NEXT_WORDS.get(prevWord.toLowerCase(Locale.ROOT));
                if (next != null) {
                    return Arrays.asList(next);
                }
            }
            return Arrays.asList("I", "The", "Thanks");
        }

        final String low = prefix.toLowerCase(Locale.ROOT);
        final boolean capFirst = Character.isUpperCase(prefix.charAt(0));
        final boolean allCaps = prefix.length() > 1 && prefix.equals(prefix.toUpperCase(Locale.ROOT));

        String directFix = TYPO_FIXES.get(low);

        List<ScoredWord> matches = new ArrayList<>();
        Set<String> seen = new HashSet<>();

        if (directFix != null) {
            matches.add(new ScoredWord(matchCase(directFix, capFirst, allCaps), 2200));
            seen.add(directFix.toLowerCase(Locale.ROOT));
        }

        for (Map.Entry<String, Integer> e : USER_FREQ.entrySet()) {
            String w = e.getKey();
            if (w.startsWith(low) && !seen.contains(w)) {
                matches.add(new ScoredWord(matchCase(w, capFirst, allCaps), 1200 + e.getValue() * 15 - (w.length() - low.length()) * 4));
                seen.add(w);
            }
        }

        for (String w : ALL_WORDS) {
            String wl = w.toLowerCase(Locale.ROOT);
            if (seen.contains(wl)) continue;
            if (wl.startsWith(low)) {
                int base = BASE_SCORE.containsKey(wl) ? BASE_SCORE.get(wl) : 100;
                int bonus = wl.equals(low) ? 500 : 0;
                matches.add(new ScoredWord(applyCaseForWord(w, capFirst, allCaps), base + bonus - (wl.length() - low.length()) * 5));
                seen.add(wl);
            } else if (low.length() >= 3 && Math.abs(wl.length() - low.length()) <= 1 && isEditDistance1(low, wl)) {
                int base = BASE_SCORE.containsKey(wl) ? BASE_SCORE.get(wl) : 100;
                matches.add(new ScoredWord(applyCaseForWord(w, capFirst, allCaps), base - 160));
                seen.add(wl);
            }
        }

        Collections.sort(matches, new Comparator<ScoredWord>() {
            @Override
            public int compare(ScoredWord a, ScoredWord b) {
                return Integer.compare(b.score, a.score);
            }
        });

        List<String> top = new ArrayList<>(3);
        for (ScoredWord sw : matches) {
            if (top.size() >= 3) break;
            if (!top.contains(sw.word)) {
                top.add(sw.word);
            }
        }

        // Always keep literal prefix available if user typed an unknown word
        if (!top.isEmpty() && !top.get(0).equalsIgnoreCase(prefix)) {
            if (top.size() == 3) {
                return Arrays.asList(prefix, top.get(0), top.get(1));
            }
            if (top.size() == 2) {
                return Arrays.asList(prefix, top.get(0), top.get(1));
            }
            return Arrays.asList(prefix, top.get(0));
        }
        if (top.isEmpty()) {
            return Collections.singletonList(prefix);
        }
        // Gboard places strongest candidate in center slot when 3 items exist
        if (top.size() == 3) {
            return Arrays.asList(top.get(1), top.get(0), top.get(2));
        }
        return top;
    }

    /**
     * Match a glide-typing letter sequence (deduped path across keys) to the best word.
     */
    public static synchronized String matchGlide(Context context, String rawSeq, boolean capitalize) {
        if (rawSeq == null || rawSeq.length() < 2) {
            return null;
        }
        ensureLoaded(context);
        // Collapse consecutive duplicates in swipe sequence
        StringBuilder sb = new StringBuilder();
        char prev = 0;
        for (int i = 0; i < rawSeq.length(); i++) {
            char c = Character.toLowerCase(rawSeq.charAt(i));
            if (c != prev && Character.isLetter(c)) {
                sb.append(c);
                prev = c;
            }
        }
        String seq = sb.toString();
        if (seq.length() < 2) {
            return null;
        }
        char first = seq.charAt(0);
        char last = seq.charAt(seq.length() - 1);

        String bestWord = null;
        int bestScore = Integer.MIN_VALUE;

        // Check both user dict and base dictionary
        for (String w : ALL_WORDS) {
            String wl = w.toLowerCase(Locale.ROOT);
            if (wl.length() < 2) continue;
            if (wl.charAt(0) != first || wl.charAt(wl.length() - 1) != last) continue;
            int score = scoreSubsequence(wl, seq);
            if (score <= 0) continue;
            Integer base = BASE_SCORE.get(wl);
            Integer uf = USER_FREQ.get(wl);
            int total = score * 20 + (base != null ? base / 10 : 0) + (uf != null ? uf * 4 : 0)
                    - Math.abs(wl.length() - Math.min(seq.length(), wl.length() + 3)) * 8;
            if (total > bestScore) {
                bestScore = total;
                bestWord = w;
            }
        }
        if (bestWord == null) {
            return null;
        }
        return capitalize ? matchCase(bestWord, true, false) : bestWord;
    }

    /** Returns how well candidate word `w` appears in order inside swipe sequence `seq`. */
    private static int scoreSubsequence(String w, String seq) {
        int pos = 0;
        int matched = 0;
        for (int i = 0; i < w.length(); i++) {
            char c = w.charAt(i);
            if (i > 0 && c == w.charAt(i - 1)) {
                matched++;
                continue;
            }
            int found = seq.indexOf(c, pos);
            if (found >= 0) {
                matched++;
                pos = found + 1;
            } else if (i == 0 || i == w.length() - 1) {
                return -1;
            }
        }
        if (matched * 100 < w.length() * 80) {
            return -1;
        }
        return matched * 10 - Math.max(0, seq.length() - w.length() * 2);
    }

    private static boolean isEditDistance1(String a, String b) {
        int la = a.length();
        int lb = b.length();
        if (Math.abs(la - lb) > 1) return false;
        int i = 0, j = 0, diffs = 0;
        while (i < la && j < lb) {
            if (a.charAt(i) == b.charAt(j)) {
                i++;
                j++;
            } else {
                // Check adjacent transposition
                if (i + 1 < la && j + 1 < lb && a.charAt(i) == b.charAt(j + 1) && a.charAt(i + 1) == b.charAt(j)) {
                    i += 2;
                    j += 2;
                    diffs++;
                } else if (la == lb) {
                    i++;
                    j++;
                    diffs++;
                } else if (la > lb) {
                    i++;
                    diffs++;
                } else {
                    j++;
                    diffs++;
                }
                if (diffs > 1) return false;
            }
        }
        if (i < la || j < lb) diffs++;
        return diffs == 1;
    }

    private static String applyCaseForWord(String dictWord, boolean capFirst, boolean allCaps) {
        if (allCaps) return dictWord.toUpperCase(Locale.ROOT);
        if (capFirst && !dictWord.isEmpty()) {
            return Character.toUpperCase(dictWord.charAt(0)) + dictWord.substring(1);
        }
        return dictWord;
    }

    private static String matchCase(String word, boolean capFirst, boolean allCaps) {
        if (allCaps) return word.toUpperCase(Locale.ROOT);
        if (capFirst && !word.isEmpty()) {
            return Character.toUpperCase(word.charAt(0)) + word.substring(1);
        }
        return word;
    }

    private static final class ScoredWord {
        final String word;
        final int score;

        ScoredWord(String word, int score) {
            this.word = word;
            this.score = score;
        }
    }
}
