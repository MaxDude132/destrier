// Text that is more than one glyph after another (included by graphics.c):
// scripts written from right to left (the Unicode bidirectional algorithm),
// letters that join or change with their neighbours (the font's GSUB and
// GPOS tables), characters the font lacks (the system's fonts) and emoji in
// color.
//
// graphics_text_walk hands a text over when graphics_text_is_plain says it
// needs any of this; the rest keeps the quick way. A paragraph becomes
// items, in the order it is read: a glyph of a font, or a picture of a few
// characters drawn by the system (in a page, and on Apple's systems, whose
// emoji are only drawn by the system). They are cut into lines, and each
// line's items put in the order they are seen.
//
// Not done: explicit direction marks (treated as absent), vertical text,
// and the reordering that Indic and Southeast Asian scripts need, except
// where the system draws them.

// ----- Tables ------------------------------------------------------------------------

typedef struct TextRange {
    int32_t first, last;
} TextRange;

static bool text_in(const TextRange *ranges, size_t count, int32_t character) {
    size_t low = 0, high = count;
    while (low < high) {
        size_t middle = (low + high) / 2;
        if (character > ranges[middle].last) {
            low = middle + 1;
        } else if (character < ranges[middle].first) {
            high = middle;
        } else {
            return true;
        }
    }
    return false;
}
#define TEXT_IN(table, character) text_in(table, sizeof table / sizeof *table, character)

// Marks written over or under the letter before them.
static const TextRange text_marks[] = {
    {0x0300, 0x036F}, {0x0483, 0x0489}, {0x0591, 0x05BD}, {0x05BF, 0x05BF}, {0x05C1, 0x05C2},
    {0x05C4, 0x05C5}, {0x05C7, 0x05C7}, {0x0610, 0x061A}, {0x064B, 0x065F}, {0x0670, 0x0670},
    {0x06D6, 0x06DC}, {0x06DF, 0x06E4}, {0x06E7, 0x06E8}, {0x06EA, 0x06ED}, {0x0711, 0x0711},
    {0x0730, 0x074A}, {0x07A6, 0x07B0}, {0x07EB, 0x07F3}, {0x0898, 0x089F}, {0x08CA, 0x08E1},
    {0x08E3, 0x08FF}, {0x1AB0, 0x1AFF}, {0x1DC0, 0x1DFF}, {0x20D0, 0x20FF}, {0xFB1E, 0xFB1E},
    {0xFE00, 0xFE0F}, {0xFE20, 0xFE2F}, {0xE0100, 0xE01EF},
};

// Characters shown as emoji unless told otherwise (Emoji_Presentation).
static const TextRange text_emoji[] = {
    {0x231A, 0x231B},   {0x23E9, 0x23EC},   {0x23F0, 0x23F0},   {0x23F3, 0x23F3},
    {0x25FD, 0x25FE},   {0x2614, 0x2615},   {0x2648, 0x2653},   {0x267F, 0x267F},
    {0x2693, 0x2693},   {0x26A1, 0x26A1},   {0x26AA, 0x26AB},   {0x26BD, 0x26BE},
    {0x26C4, 0x26C5},   {0x26CE, 0x26CE},   {0x26D4, 0x26D4},   {0x26EA, 0x26EA},
    {0x26F2, 0x26F3},   {0x26F5, 0x26F5},   {0x26FA, 0x26FA},   {0x26FD, 0x26FD},
    {0x2705, 0x2705},   {0x270A, 0x270B},   {0x2728, 0x2728},   {0x274C, 0x274C},
    {0x274E, 0x274E},   {0x2753, 0x2755},   {0x2757, 0x2757},   {0x2795, 0x2797},
    {0x27B0, 0x27B0},   {0x27BF, 0x27BF},   {0x2B1B, 0x2B1C},   {0x2B50, 0x2B50},
    {0x2B55, 0x2B55},   {0x1F004, 0x1F004}, {0x1F0CF, 0x1F0CF}, {0x1F18E, 0x1F18E},
    {0x1F191, 0x1F19A}, {0x1F1E6, 0x1F1FF}, {0x1F201, 0x1F201}, {0x1F21A, 0x1F21A},
    {0x1F22F, 0x1F22F}, {0x1F232, 0x1F236}, {0x1F238, 0x1F23A}, {0x1F250, 0x1F251},
    {0x1F300, 0x1F64F}, {0x1F680, 0x1F6FF}, {0x1F7E0, 0x1F7EB}, {0x1F7F0, 0x1F7F0},
    {0x1F90C, 0x1F9FF}, {0x1FA70, 0x1FAFF},
};

// Characters a line may be cut after or before: written without spaces.
static const TextRange text_wide[] = {
    {0x1100, 0x11FF},   {0x2E80, 0x303F},   {0x3040, 0x30FF},   {0x3100, 0x4DBF},
    {0x4E00, 0x9FFF},   {0xA960, 0xA97F},   {0xAC00, 0xD7FF},   {0xF900, 0xFAFF},
    {0xFE30, 0xFE4F},   {0xFF00, 0xFF60},   {0xFFE0, 0xFFE6},   {0x20000, 0x3FFFD},
};

// Characters that are never seen, only change those around them.
static const TextRange text_unseen[] = {
    {0x00AD, 0x00AD}, {0x061C, 0x061C}, {0x200B, 0x200F},   {0x202A, 0x202E},
    {0x2060, 0x206F}, {0xFE00, 0xFE0F}, {0xFEFF, 0xFEFF},   {0xE0000, 0xE01EF},
};

// Arabic letters that join only the letter before them, and those that
// join none (the rest of the blocks join both).
static const TextRange text_joins_before[] = {
    {0x0622, 0x0625}, {0x0627, 0x0627}, {0x0629, 0x0629}, {0x062F, 0x0632}, {0x0648, 0x0648},
    {0x0671, 0x0673}, {0x0675, 0x0677}, {0x0688, 0x0699}, {0x06C0, 0x06C0}, {0x06C3, 0x06CB},
    {0x06CD, 0x06CD}, {0x06CF, 0x06CF}, {0x06D2, 0x06D3}, {0x06D5, 0x06D5}, {0x06EE, 0x06EF},
    {0x0759, 0x075B}, {0x076B, 0x076C}, {0x0771, 0x0771}, {0x0773, 0x0774}, {0x0778, 0x0779},
    {0x08AA, 0x08AC}, {0x08AE, 0x08AE}, {0x08B1, 0x08B2}, {0x08B9, 0x08B9},
};
static const TextRange text_joins_none[] = {
    {0x0600, 0x061F}, {0x0621, 0x0621}, {0x0660, 0x066D}, {0x0674, 0x0674}, {0x06D4, 0x06D4},
    {0x06DD, 0x06DE}, {0x06E5, 0x06E6}, {0x06E9, 0x06E9}, {0x06F0, 0x06F9}, {0x06FD, 0x06FE},
    {0x08AD, 0x08AD},
};

static bool text_is_mark(int32_t character) { return TEXT_IN(text_marks, character); }
static bool text_is_regional(int32_t c) { return c >= 0x1F1E6 && c <= 0x1F1FF; }
static bool text_is_wide(int32_t c) { return c >= 0x1100 && TEXT_IN(text_wide, c); }

// ----- Which way it is read ------------------------------------------------------------

// The bidirectional classes of the Unicode algorithm (UAX 9).
enum {
    TEXT_L, TEXT_R, TEXT_AL, TEXT_EN, TEXT_ES, TEXT_ET, TEXT_AN, TEXT_CS, TEXT_NSM, TEXT_BN,
    TEXT_WS, TEXT_ON
};

static int text_class(int32_t c) {
    if (c < 0x80) {
        if (c >= '0' && c <= '9') return TEXT_EN;
        if ((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z')) return TEXT_L;
        if (c == ' ' || c == '\t') return TEXT_WS;
        if (c == '+' || c == '-') return TEXT_ES;
        if (c == '#' || c == '$' || c == '%') return TEXT_ET;
        if (c == ',' || c == '.' || c == '/' || c == ':') return TEXT_CS;
        return TEXT_ON;
    }
    if (c < 0xC0) {
        if (c == 0xA0) return TEXT_CS;
        if ((c >= 0xA2 && c <= 0xA5) || c == 0xB0 || c == 0xB1) return TEXT_ET;
        if (c == 0xB2 || c == 0xB3 || c == 0xB9) return TEXT_EN;
        return c == 0xAA || c == 0xB5 || c == 0xBA ? TEXT_L : TEXT_ON;
    }
    if (c == 0xD7 || c == 0xF7) return TEXT_ON;
    if (text_is_mark(c)) return TEXT_NSM;
    if (c < 0x590) return TEXT_L;
    if (c < 0x600) return TEXT_R;
    if (c < 0x7C0) {
        if (c <= 0x605 || (c >= 0x660 && c <= 0x669) || c == 0x66B || c == 0x66C || c == 0x6DD) {
            return TEXT_AN;
        }
        if (c >= 0x6F0 && c <= 0x6F9) return TEXT_EN;
        if (c == 0x609 || c == 0x60A || c == 0x66A) return TEXT_ET;
        if (c == 0x60C) return TEXT_CS;
        return c == 0x606 || c == 0x607 || c == 0x60E || c == 0x60F ? TEXT_ON : TEXT_AL;
    }
    if (c < 0x860) return TEXT_R;
    if (c < 0x900) return c == 0x8E2 ? TEXT_AN : TEXT_AL;
    if (c == 0x200E) return TEXT_L;
    if (c == 0x200F) return TEXT_R;
    if (TEXT_IN(text_unseen, c)) return TEXT_BN;
    if ((c >= 0x2000 && c <= 0x200A) || c == 0x2028 || c == 0x202F || c == 0x205F || c == 0x3000) {
        return TEXT_WS;
    }
    if (c >= 0x2010 && c <= 0x2BFF) {
        if ((c >= 0x2030 && c <= 0x2034) || (c >= 0x20A0 && c <= 0x20CF)) return TEXT_ET;
        if (c == 0x2070 || (c >= 0x2074 && c <= 0x2079) || (c >= 0x2080 && c <= 0x2089)) {
            return TEXT_EN;
        }
        return c == 0x2071 || c == 0x207F || (c >= 0x2090 && c <= 0x209C) ? TEXT_L : TEXT_ON;
    }
    if ((c >= 0x3001 && c <= 0x3004) || (c >= 0x3008 && c <= 0x3020)) return TEXT_ON;
    if (c >= 0xFB1D && c <= 0xFB4F) return TEXT_R;
    if ((c >= 0xFB50 && c <= 0xFDFF) || (c >= 0xFE70 && c <= 0xFEFC)) return TEXT_AL;
    if ((c >= 0x10800 && c <= 0x10FFF) || (c >= 0x1E800 && c <= 0x1EFFF)) return TEXT_R;
    return c >= 0x1F000 && c <= 0x1FAFF ? TEXT_ON : TEXT_L;
}

// What a character read from right to left looks like: brackets turn.
static int32_t text_mirrored(int32_t c) {
    static const int32_t pairs[][2] = {
        {'(', ')'},       {'[', ']'},       {'{', '}'},       {'<', '>'},       {0xAB, 0xBB},
        {0x2039, 0x203A}, {0x2264, 0x2265}, {0x27E8, 0x27E9}, {0x3008, 0x3009},
    };
    for (size_t at = 0; at < sizeof pairs / sizeof *pairs; at++) {
        if (c == pairs[at][0]) return pairs[at][1];
        if (c == pairs[at][1]) return pairs[at][0];
    }
    return c;
}

// The level of each character: even from left to right, odd from right to
// left. The paragraph goes the way of its first letter (`*base`).
static void text_levels(const int32_t *text, int64_t count, uint8_t *levels, int *base) {
    uint8_t *kinds = malloc((size_t)count + 1);
    *base = 0;
    bool known = false, turned = false;
    for (int64_t at = 0; at < count; at++) {
        kinds[at] = (uint8_t)text_class(text[at]);
        bool backward = kinds[at] == TEXT_R || kinds[at] == TEXT_AL;
        turned = turned || backward || kinds[at] == TEXT_AN;
        if (!known && (backward || kinds[at] == TEXT_L)) {
            known = true;
            *base = backward ? 1 : 0;
        }
    }
    if (!turned) {
        memset(levels, 0, (size_t)count);
        free(kinds);
        return;
    }
    int edge = *base == 1 ? TEXT_R : TEXT_L;
    // W1 to W3: marks take the class before them, European digits after an
    // Arabic letter are Arabic ones.
    int before = edge, strong = edge;
    for (int64_t at = 0; at < count; at++) {
        if (kinds[at] == TEXT_NSM || kinds[at] == TEXT_BN) {
            kinds[at] = (uint8_t)before;
        }
        before = kinds[at];
        if (kinds[at] == TEXT_L || kinds[at] == TEXT_R || kinds[at] == TEXT_AL) {
            strong = kinds[at];
        } else if (kinds[at] == TEXT_EN && strong == TEXT_AL) {
            kinds[at] = TEXT_AN;
        }
    }
    for (int64_t at = 0; at < count; at++) {
        if (kinds[at] == TEXT_AL) {
            kinds[at] = TEXT_R;
        }
    }
    // W4 to W6: what separates and ends numbers.
    for (int64_t at = 1; at + 1 < count; at++) {
        int left = kinds[at - 1], right = kinds[at + 1];
        if (left == right && ((kinds[at] == TEXT_ES && left == TEXT_EN) ||
                              (kinds[at] == TEXT_CS && (left == TEXT_EN || left == TEXT_AN)))) {
            kinds[at] = (uint8_t)left;
        }
    }
    for (int64_t at = 0; at < count;) {
        if (kinds[at] != TEXT_ET) {
            at++;
            continue;
        }
        int64_t end = at;
        while (end < count && kinds[end] == TEXT_ET) {
            end++;
        }
        bool joined = (at > 0 && kinds[at - 1] == TEXT_EN) || (end < count && kinds[end] == TEXT_EN);
        for (; at < end; at++) {
            kinds[at] = joined ? TEXT_EN : TEXT_ON;
        }
    }
    // W7: European digits among left to right letters are part of them.
    strong = edge;
    for (int64_t at = 0; at < count; at++) {
        if (kinds[at] == TEXT_ES || kinds[at] == TEXT_CS) {
            kinds[at] = TEXT_ON;
        }
        if (kinds[at] == TEXT_L || kinds[at] == TEXT_R) {
            strong = kinds[at];
        } else if (kinds[at] == TEXT_EN && strong == TEXT_L) {
            kinds[at] = TEXT_L;
        }
    }
    // N0: both brackets of a pair go one way: the paragraph's when something
    // between them does, else that of what is inside, when it is also that
    // of what is before.
    for (int64_t at = 0; at < count; at++) {
        int32_t closing = text_mirrored(text[at]);
        if (kinds[at] != TEXT_ON || closing <= text[at]) {
            continue;
        }
        int deep = 0;
        int64_t end = at + 1;
        bool same = false, other = false;
        for (; end < count && !(text[end] == closing && deep == 0); end++) {
            deep += text[end] == text[at] ? 1 : text[end] == closing ? -1 : 0;
            int way = kinds[end] == TEXT_L ? TEXT_L
                      : kinds[end] == TEXT_R || kinds[end] == TEXT_EN || kinds[end] == TEXT_AN
                          ? TEXT_R
                          : TEXT_ON;
            same = same || way == edge;
            other = other || (way != TEXT_ON && way != edge);
        }
        if (end == count || (!same && !other)) {
            continue;
        }
        int way = edge;
        if (!same) {
            int64_t back = at - 1;
            while (back >= 0 && (kinds[back] == TEXT_ON || kinds[back] == TEXT_WS)) {
                back--;
            }
            int earlier = back < 0 ? edge : kinds[back] == TEXT_L ? TEXT_L : TEXT_R;
            way = earlier;
        }
        kinds[at] = kinds[end] = (uint8_t)way;
    }
    // N1 and N2: the rest goes the way of both its sides, or the
    // paragraph's. Then the levels.
    for (int64_t at = 0; at < count;) {
        if (kinds[at] != TEXT_ON && kinds[at] != TEXT_WS) {
            at++;
            continue;
        }
        int64_t end = at;
        while (end < count && (kinds[end] == TEXT_ON || kinds[end] == TEXT_WS)) {
            end++;
        }
        int left = at == 0 ? edge : kinds[at - 1] == TEXT_L ? TEXT_L : TEXT_R;
        int right = end == count ? edge : kinds[end] == TEXT_L ? TEXT_L : TEXT_R;
        for (; at < end; at++) {
            kinds[at] = (uint8_t)(left == right ? left : edge);
        }
    }
    for (int64_t at = 0; at < count; at++) {
        if (*base == 1) {
            levels[at] = kinds[at] == TEXT_R ? 1 : 2;
        } else {
            levels[at] = kinds[at] == TEXT_L ? 0 : kinds[at] == TEXT_R ? 1 : 2;
        }
    }
    free(kinds);
}

// ----- Items ------------------------------------------------------------------------------

// The number of the "font" whose glyphs are pictures drawn by the system.
// (Fonts are numbered from 0 and stay under it.)
#define TEXT_PICTURES 4000

enum { TEXT_ALONE = 1, TEXT_FIRST, TEXT_MIDDLE, TEXT_LAST };  // how a letter joins

typedef struct TextItem {
    int32_t font, glyph;
    int32_t first, count;  // the characters it shows
    int32_t character;     // the first of them
    int32_t base;          // for a mark: the item it sits on (-1 for none)
    double advance, x, y;  // in ems; where a mark sits, from its base's pen
    uint8_t level, form;
    uint8_t part;  // for a mark: which letter of a ligature it is on (0: the last)
    bool unseen;
} TextItem;

typedef struct TextItems {
    TextItem *data;
    int32_t count, capacity;
} TextItems;

static void text_insert(TextItems *items, int32_t at, TextItem item) {
    if (items->count == items->capacity) {
        items->capacity = items->capacity == 0 ? 32 : items->capacity * 2;
        items->data = realloc(items->data, (size_t)items->capacity * sizeof *items->data);
    }
    memmove(items->data + at + 1, items->data + at,
            (size_t)(items->count - at) * sizeof *items->data);
    items->data[at] = item;
    items->count++;
}

// ----- OpenType: the font's tables ---------------------------------------------------------

// All reads are checked against the font's end: 0 past it.
static uint32_t text_u16(const GraphicsFont *font, uint32_t at) {
    return (int64_t)at + 2 <= font->length
               ? (uint32_t)(font->info.data[at] << 8 | font->info.data[at + 1])
               : 0;
}

static int32_t text_i16(const GraphicsFont *font, uint32_t at) {
    return (int16_t)text_u16(font, at);
}

static uint32_t text_u32(const GraphicsFont *font, uint32_t at) {
    return text_u16(font, at) << 16 | text_u16(font, at + 2);
}

static uint32_t text_table(const GraphicsFont *font, const char *tag) {
    uint32_t start = (uint32_t)font->info.fontstart;
    uint32_t count = text_u16(font, start + 4);
    for (uint32_t index = 0; index < count; index++) {
        uint32_t at = start + 12 + 16 * index;
        if ((int64_t)at + 16 <= font->length && memcmp(font->info.data + at, tag, 4) == 0) {
            return text_u32(font, at + 8);
        }
    }
    return 0;
}

static bool text_glyph_fits(const GraphicsFont *font, int32_t glyph, int depth) {
    const stbtt_fontinfo *info = &font->info;
    if (info->cff.size > 0) {
        return true;  // (its reads stop at the table's end)
    }
    if (glyph < 0 || glyph >= info->numGlyphs || depth > 8) {
        return false;
    }
    bool wide = info->indexToLocFormat != 0;
    int64_t place = (int64_t)info->loca + (int64_t)glyph * (wide ? 4 : 2);
    if (place + (wide ? 8 : 4) > font->length) {
        return false;
    }
    int64_t start = wide ? text_u32(font, (uint32_t)place) : 2 * text_u16(font, (uint32_t)place);
    int64_t end =
        wide ? text_u32(font, (uint32_t)place + 4) : 2 * text_u16(font, (uint32_t)place + 2);
    if (start == end) {
        return true;  // nothing to draw
    }
    int64_t at = info->glyf + start;
    if (at + 10 > font->length) {
        return false;
    }
    int32_t contours = text_i16(font, (uint32_t)at);
    at += 10;
    if (contours < 0) {
        // Made of other glyphs, each with its place and its size.
        for (;;) {
            if (at + 4 > font->length) {
                return false;
            }
            uint32_t flags = text_u16(font, (uint32_t)at);
            if (!text_glyph_fits(font, (int32_t)text_u16(font, (uint32_t)at + 2), depth + 1)) {
                return false;
            }
            at += 4 + (flags & 1 ? 4 : 2) + (flags & 8 ? 2 : flags & 64 ? 4 : flags & 128 ? 8 : 0);
            if (at > font->length) {
                return false;
            }
            if (!(flags & 32)) {
                return true;
            }
        }
    }
    if (contours == 0) {
        return true;
    }
    if (at + 2 * (int64_t)contours + 2 > font->length) {
        return false;
    }
    // Each contour ends after the one before it.
    int64_t last = -1;
    for (int32_t contour = 0; contour < contours; contour++) {
        int64_t point = text_u16(font, (uint32_t)(at + 2 * contour));
        if (point < last) {
            return false;
        }
        last = point;
    }
    at += 2 * (int64_t)contours;
    at += 2 + (int64_t)text_u16(font, (uint32_t)at);
    // The points' flags, then what they say the coordinates take.
    int64_t taken = 0;
    for (int64_t point = 0; point <= last; point++) {
        if (at + 2 > font->length) {
            return false;
        }
        unsigned char flags = info->data[at++];
        int64_t each = (flags & 2 ? 1 : flags & 16 ? 0 : 2) + (flags & 4 ? 1 : flags & 32 ? 0 : 2);
        taken += each;
        if (flags & 8) {
            int64_t more = info->data[at++];
            taken += each * (more < last - point ? more : last - point);
            point += more;
        }
    }
    return at + taken <= font->length;
}

static uint32_t text_tag(const char *tag) {
    return (uint32_t)(unsigned char)tag[0] << 24 | (uint32_t)(unsigned char)tag[1] << 16 |
           (uint32_t)(unsigned char)tag[2] << 8 | (uint32_t)(unsigned char)tag[3];
}

static bool text_feature(const GraphicsFont *font, uint32_t table, uint32_t script,
                         const char *feature, uint8_t *wanted, uint32_t lookups);

static bool text_font_read(GraphicsFont *font, const unsigned char *data, int offset) {
    // Every table is in the file, or the file is not read at all.
    font->info.data = (unsigned char *)data;
    if ((int64_t)offset + 12 > font->length) {
        return false;
    }
    int64_t tables = text_u16(font, (uint32_t)offset + 4);
    if (offset + 12 + 16 * tables > font->length) {
        return false;
    }
    for (int64_t index = 0; index < tables; index++) {
        uint32_t entry = (uint32_t)(offset + 12 + 16 * index);
        if ((int64_t)text_u32(font, entry + 8) + text_u32(font, entry + 12) > font->length) {
            return false;
        }
    }
    if (!stbtt_InitFont(&font->info, data, offset)) {
        // A font of pictures has no outlines, which stb_truetype asks for:
        // its characters' table and its measures are enough.
        stbtt_fontinfo *info = &font->info;
        if (offset + 12 >= font->length) {
            return false;
        }
        *info = (stbtt_fontinfo){.data = (unsigned char *)data, .fontstart = offset};
        info->head = (int)text_table(font, "head");
        info->hhea = (int)text_table(font, "hhea");
        info->hmtx = (int)text_table(font, "hmtx");
        info->numGlyphs = (int)text_u16(font, text_table(font, "maxp") + 4);
        uint32_t characters = text_table(font, "cmap");
        uint32_t count = characters != 0 ? text_u16(font, characters + 2) : 0;
        for (uint32_t index = 0; index < count; index++) {
            uint32_t record = characters + 4 + 8 * index;
            uint32_t table = characters + text_u32(font, record + 4);
            // The one with every character (format 12) over the others.
            if (info->index_map == 0 || text_u16(font, table) == 12) {
                info->index_map = (int)table;
            }
        }
        if (text_table(font, "CBDT") == 0 || info->head == 0 || info->hhea == 0 ||
            info->hmtx == 0 || info->index_map == 0) {
            return false;
        }
    }
    font->substitutions = text_table(font, "GSUB");
    font->positions = text_table(font, "GPOS");
    uint32_t definitions = text_table(font, "GDEF");
    uint32_t classes = definitions != 0 ? text_u16(font, definitions + 4) : 0;
    font->glyph_classes = classes != 0 ? definitions + classes : 0;
    font->bitmaps = text_table(font, "CBDT");
    font->bitmap_places = font->bitmaps != 0 ? text_table(font, "CBLC") : 0;
    font->palettes = text_table(font, "CPAL");
    font->layers = font->palettes != 0 ? text_table(font, "COLR") : 0;
    static const char *const features[] = {"liga", "clig", "calt", "rlig"};
    for (size_t at = 0; at < sizeof features / sizeof *features; at++) {
        uint32_t lookups =
            font->substitutions != 0
                ? text_u16(font, font->substitutions + text_u16(font, font->substitutions + 8))
                : 0;
        uint8_t *wanted = calloc(lookups + 1, 1);
        font->ligates = text_feature(font, font->substitutions, text_tag("latn"), features[at],
                                     wanted, lookups) ||
                        font->ligates;
        free(wanted);
    }
    return true;
}

// A glyph's place in a coverage table, -1 when it is not in it.
static int32_t text_covered(const GraphicsFont *font, uint32_t at, int32_t glyph) {
    uint32_t format = text_u16(font, at), count = text_u16(font, at + 2);
    uint32_t low = 0, high = count;
    while (low < high) {
        uint32_t middle = (low + high) / 2;
        if (format == 1) {
            int32_t found = (int32_t)text_u16(font, at + 4 + 2 * middle);
            if (found == glyph) return (int32_t)middle;
            if (found < glyph) low = middle + 1; else high = middle;
        } else if (format == 2) {
            uint32_t range = at + 4 + 6 * middle;
            if (glyph < (int32_t)text_u16(font, range)) {
                high = middle;
            } else if (glyph > (int32_t)text_u16(font, range + 2)) {
                low = middle + 1;
            } else {
                return (int32_t)text_u16(font, range + 4) + glyph - (int32_t)text_u16(font, range);
            }
        } else {
            return -1;
        }
    }
    return -1;
}

static uint32_t text_glyph_class(const GraphicsFont *font, uint32_t at, int32_t glyph) {
    uint32_t format = text_u16(font, at);
    if (format == 1) {
        int32_t index = glyph - (int32_t)text_u16(font, at + 2);
        return index >= 0 && index < (int32_t)text_u16(font, at + 4)
                   ? text_u16(font, at + 6 + 2 * (uint32_t)index)
                   : 0;
    }
    uint32_t low = 0, high = format == 2 ? text_u16(font, at + 2) : 0;
    while (low < high) {
        uint32_t middle = (low + high) / 2, range = at + 4 + 6 * middle;
        if (glyph < (int32_t)text_u16(font, range)) {
            high = middle;
        } else if (glyph > (int32_t)text_u16(font, range + 2)) {
            low = middle + 1;
        } else {
            return text_u16(font, range + 4);
        }
    }
    return 0;
}

// Whether a lookup with `flags` passes over `item`: marks, bases or
// ligatures it ignores.
static bool text_ignored(const GraphicsFont *font, uint32_t flags, const TextItem *item) {
    if ((flags & 0x0E) == 0 || font->glyph_classes == 0) {
        return (flags & 8) != 0 && text_is_mark(item->character);
    }
    uint32_t kind = text_glyph_class(font, font->glyph_classes, item->glyph);
    return (kind == 1 && (flags & 2)) || (kind == 2 && (flags & 4)) || (kind == 3 && (flags & 8));
}

// The item `steps` places on (or back) from `at`, those ignored passed
// over; -1 past the ends.
static int32_t text_step(const GraphicsFont *font, const TextItems *items, uint32_t flags,
                         int32_t at, int way) {
    for (at += way; at >= 0 && at < items->count; at += way) {
        if (!text_ignored(font, flags, &items->data[at])) {
            return at;
        }
    }
    return -1;
}

static bool text_apply(const GraphicsFont *font, uint32_t lookup, TextItems *items, int32_t *at,
                       int depth);

#define TEXT_LONGEST 32

// Whether an item fits `value` of a context rule: a glyph (format 1), a
// class (2) or a coverage (3).
static bool text_fits(const GraphicsFont *font, uint32_t format, uint32_t subtable,
                      uint32_t classes, uint32_t value, int32_t glyph) {
    return format == 1   ? (int32_t)value == glyph
           : format == 2 ? text_glyph_class(font, classes, glyph) == value
                         : text_covered(font, subtable + value, glyph) >= 0;
}

// One rule of a contextual lookup: what comes before, the input (its first
// already matched but in format 3) and what comes after; then the lookups
// it applies inside.
static bool text_rule(const GraphicsFont *font, uint32_t flags, uint32_t format, uint32_t subtable,
                      const uint32_t classes[3], uint32_t rule, bool chained, TextItems *items,
                      int32_t *at, int depth) {
    uint32_t read = rule;
    int32_t matched[TEXT_LONGEST];
    uint32_t before = 0, before_at = 0, records = 0;
    if (chained) {
        before = text_u16(font, read);
        before_at = read + 2;
        read = before_at + 2 * before;
    }
    uint32_t inputs = text_u16(font, read);
    read += 2;
    if (!chained) {
        records = text_u16(font, read);
        read += 2;
    }
    if (inputs == 0 || inputs > TEXT_LONGEST) {
        return false;
    }
    int32_t place = *at;
    for (uint32_t index = 0; index < inputs; index++) {
        if (index > 0) {
            place = text_step(font, items, flags, place, 1);
        }
        if (place < 0) {
            return false;
        }
        if (index > 0 || format == 3) {
            if (!text_fits(font, format, subtable, classes[1], text_u16(font, read),
                           items->data[place].glyph)) {
                return false;
            }
            read += 2;
        }
        matched[index] = place;
    }
    if (chained) {
        int32_t back = *at;
        for (uint32_t index = 0; index < before; index++) {
            back = text_step(font, items, flags, back, -1);
            if (back < 0 || !text_fits(font, format, subtable, classes[0],
                                       text_u16(font, before_at + 2 * index),
                                       items->data[back].glyph)) {
                return false;
            }
        }
        uint32_t after = text_u16(font, read);
        read += 2;
        int32_t ahead = place;
        for (uint32_t index = 0; index < after; index++, read += 2) {
            ahead = text_step(font, items, flags, ahead, 1);
            if (ahead < 0 || !text_fits(font, format, subtable, classes[2], text_u16(font, read),
                                        items->data[ahead].glyph)) {
                return false;
            }
        }
        records = text_u16(font, read);
        read += 2;
    }
    for (uint32_t index = 0; index < records; index++, read += 4) {
        uint32_t which = text_u16(font, read);
        if (which >= inputs || matched[which] < 0) {
            continue;
        }
        int32_t size = items->count, inside = matched[which];
        text_apply(font, text_u16(font, read + 2), items, &inside, depth + 1);
        // Glyphs joined or cut: those after them moved.
        int32_t moved = items->count - size;
        for (uint32_t later = which + 1; moved != 0 && later < inputs; later++) {
            matched[later] += moved;
            if (matched[later] <= matched[which]) {
                matched[later] = -1;
            }
        }
        place += moved;
    }
    *at = (place > *at ? place : *at) + 1;
    return true;
}

static bool text_context(const GraphicsFont *font, uint32_t flags, uint32_t subtable, bool chained,
                         TextItems *items, int32_t *at, int depth) {
    uint32_t format = text_u16(font, subtable);
    int32_t glyph = items->data[*at].glyph;
    uint32_t classes[3] = {0, 0, 0};
    if (format == 3) {
        // (A plain context counts its lookups before its coverages.)
        return text_rule(font, flags, 3, subtable, classes, subtable + 2, chained, items, at, depth);
    }
    int32_t set = text_covered(font, subtable + text_u16(font, subtable + 2), glyph);
    if (set < 0 || (format != 1 && format != 2)) {
        return false;
    }
    uint32_t sets = subtable + 4;
    if (format == 2) {
        uint32_t kinds = chained ? 3 : 1;
        for (uint32_t index = 0; index < kinds; index++) {
            classes[chained ? index : 1] = subtable + text_u16(font, sets + 2 * index);
        }
        sets += 2 * kinds;
        set = (int32_t)text_glyph_class(font, classes[1], glyph);
    }
    if (set >= (int32_t)text_u16(font, sets)) {
        return false;
    }
    uint32_t offset = text_u16(font, sets + 2 + 2 * (uint32_t)set);
    if (offset == 0) {
        return false;
    }
    uint32_t rules = subtable + offset, count = text_u16(font, rules);
    for (uint32_t index = 0; index < count; index++) {
        if (text_rule(font, flags, format, subtable, classes,
                      rules + text_u16(font, rules + 2 + 2 * index), chained, items, at, depth)) {
            return true;
        }
    }
    return false;
}

// Applies one subtable of the substitution lookup of `kind` at `*at`, moved
// past what it changed; false when it does not apply there.
static bool text_substitute(const GraphicsFont *font, uint32_t kind, uint32_t flags,
                            uint32_t subtable, TextItems *items, int32_t *at, int depth) {
    if (kind == 7) {
        return text_substitute(font, text_u16(font, subtable + 2), flags,
                               subtable + text_u32(font, subtable + 4), items, at,
                               depth < 6 ? depth + 1 : 100);
    }
    if (depth > 8) {
        return false;
    }
    if (kind == 5 || kind == 6) {
        return text_context(font, flags, subtable, kind == 6, items, at, depth);
    }
    TextItem *item = &items->data[*at];
    int32_t covered =
        text_covered(font, subtable + text_u16(font, subtable + 2), item->glyph);
    if (covered < 0) {
        return false;
    }
    if (kind == 1) {
        if (text_u16(font, subtable) == 1) {
            item->glyph = (item->glyph + text_i16(font, subtable + 4)) & 0xFFFF;
        } else {
            item->glyph = (int32_t)text_u16(font, subtable + 6 + 2 * (uint32_t)covered);
        }
        (*at)++;
        return true;
    }
    uint32_t set = subtable + text_u16(font, subtable + 6 + 2 * (uint32_t)covered);
    if (kind == 2) {
        uint32_t count = text_u16(font, set);
        if (count == 0 || count > TEXT_LONGEST) {
            return false;
        }
        TextItem first = *item;
        item->glyph = (int32_t)text_u16(font, set + 2);
        for (uint32_t index = 1; index < count; index++) {
            TextItem more = first;
            more.glyph = (int32_t)text_u16(font, set + 2 + 2 * index);
            more.count = 0;
            text_insert(items, *at + (int32_t)index, more);
        }
        *at += (int32_t)count;
        return true;
    }
    if (kind != 4) {
        return false;
    }
    uint32_t ligatures = text_u16(font, set);
    for (uint32_t index = 0; index < ligatures; index++) {
        uint32_t ligature = set + text_u16(font, set + 2 + 2 * index);
        uint32_t parts = text_u16(font, ligature + 2);
        if (parts == 0 || parts > TEXT_LONGEST) {
            continue;
        }
        int32_t matched[TEXT_LONGEST], place = *at;
        uint32_t found = 1;
        matched[0] = place;
        for (; found < parts; found++) {
            place = text_step(font, items, flags, place, 1);
            if (place < 0 ||
                items->data[place].glyph != (int32_t)text_u16(font, ligature + 2 + 2 * found)) {
                break;
            }
            matched[found] = place;
        }
        if (found < parts) {
            continue;
        }
        for (uint32_t part = 1; part < parts; part++) {
            for (int32_t between = matched[part - 1] + 1; between < matched[part]; between++) {
                items->data[between].part = (uint8_t)part;
            }
        }
        TextItem *joined = &items->data[*at];
        joined->glyph = (int32_t)text_u16(font, ligature);
        // The parts go; the marks between them stay, after the whole.
        for (uint32_t part = parts - 1; part > 0; part--) {
            joined->count += items->data[matched[part]].count;
            memmove(items->data + matched[part], items->data + matched[part] + 1,
                    (size_t)(items->count - matched[part] - 1) * sizeof *items->data);
            items->count--;
        }
        (*at)++;
        return true;
    }
    return false;
}

static bool text_apply(const GraphicsFont *font, uint32_t lookup, TextItems *items, int32_t *at,
                       int depth) {
    uint32_t list = font->substitutions + text_u16(font, font->substitutions + 8);
    if (depth > 8 || lookup >= text_u16(font, list) ||
        text_ignored(font, text_u16(font, list + text_u16(font, list + 2 + 2 * lookup) + 2),
                     &items->data[*at])) {
        return false;
    }
    uint32_t table = list + text_u16(font, list + 2 + 2 * lookup);
    uint32_t kind = text_u16(font, table), flags = text_u16(font, table + 2);
    uint32_t count = text_u16(font, table + 4);
    for (uint32_t index = 0; index < count; index++) {
        if (text_substitute(font, kind, flags, table + text_u16(font, table + 6 + 2 * index), items,
                            at, depth)) {
            return true;
        }
    }
    return false;
}

// Marks in `wanted` (a byte for each lookup) the lookups of `feature` in
// `table` (GSUB or GPOS) for `script`, or for every script when it has no
// table of its own. Gives whether there were any.
static bool text_feature(const GraphicsFont *font, uint32_t table, uint32_t script,
                         const char *feature, uint8_t *wanted, uint32_t lookups) {
    if (table == 0) {
        return false;
    }
    uint32_t scripts = table + text_u16(font, table + 4), count = text_u16(font, scripts);
    uint32_t chosen = 0, usual = 0, latin = 0;
    for (uint32_t index = 0; index < count; index++) {
        uint32_t record = scripts + 2 + 6 * index, tag = text_u32(font, record);
        uint32_t at = scripts + text_u16(font, record + 4);
        if (tag == script) chosen = at;
        if (tag == text_tag("DFLT")) usual = at;
        if (tag == text_tag("latn")) latin = at;
    }
    chosen = chosen != 0 ? chosen : usual != 0 ? usual : latin;
    if (chosen == 0 || text_u16(font, chosen) == 0) {
        return false;
    }
    uint32_t language = chosen + text_u16(font, chosen);
    uint32_t features = table + text_u16(font, table + 6);
    uint32_t listed = text_u16(font, language + 4), tag = text_tag(feature);
    bool found = false;
    for (uint32_t index = 0; index < listed; index++) {
        uint32_t record = features + 2 + 6 * text_u16(font, language + 6 + 2 * index);
        if (text_u32(font, record) != tag) {
            continue;
        }
        uint32_t at = features + text_u16(font, record + 4), used = text_u16(font, at + 2);
        for (uint32_t each = 0; each < used; each++) {
            uint32_t lookup = text_u16(font, at + 4 + 2 * each);
            if (lookup < lookups) {
                wanted[lookup] = 1;
                found = true;
            }
        }
    }
    return found;
}

// The substitutions of `features` (ending with NULL) over `items`, all at
// once, in the font's order; those of a joining form only for its letters.
static void text_features(const GraphicsFont *font, uint32_t script, const char *const *features,
                          int form, TextItems *items) {
    if (font->substitutions == 0) {
        return;
    }
    uint32_t list = font->substitutions + text_u16(font, font->substitutions + 8);
    uint32_t lookups = text_u16(font, list);
    uint8_t *wanted = calloc(lookups + 1, 1);
    bool any = false;
    for (; *features != NULL; features++) {
        any = text_feature(font, font->substitutions, script, *features, wanted, lookups) || any;
    }
    for (uint32_t lookup = 0; any && lookup < lookups; lookup++) {
        for (int32_t at = 0; wanted[lookup] && at < items->count;) {
            if ((form != 0 && items->data[at].form != form) ||
                !text_apply(font, lookup, items, &at, 0)) {
                at++;
            }
        }
    }
    free(wanted);
}

// Where the anchor at `at` is, in font units.
static void text_anchor(const GraphicsFont *font, uint32_t at, double *x, double *y) {
    *x = text_i16(font, at + 2);
    *y = text_i16(font, at + 4);
}

// Sets the mark at `mark` on the item at `base` by the font's anchors;
// false when it has none for them.
static bool text_attach(const GraphicsFont *font, uint32_t script, TextItems *items, int32_t base,
                        int32_t mark) {
    if (font->positions == 0) {
        return false;
    }
    uint32_t list = font->positions + text_u16(font, font->positions + 8);
    uint32_t lookups = text_u16(font, list);
    uint8_t *wanted = calloc(lookups + 1, 1);
    bool found = false;
    if (text_feature(font, font->positions, script, "mark", wanted, lookups)) {
        for (uint32_t lookup = 0; !found && lookup < lookups; lookup++) {
            uint32_t table = list + text_u16(font, list + 2 + 2 * lookup);
            uint32_t count = wanted[lookup] ? text_u16(font, table + 4) : 0;
            for (uint32_t index = 0; !found && index < count; index++) {
                uint32_t kind = text_u16(font, table);
                uint32_t at = table + text_u16(font, table + 6 + 2 * index);
                if (kind == 9) {
                    kind = text_u16(font, at + 2);
                    at += text_u32(font, at + 4);
                }
                if (kind != 4 && kind != 5) {
                    continue;
                }
                int32_t marked = text_covered(font, at + text_u16(font, at + 2),
                                              items->data[mark].glyph);
                int32_t based = text_covered(font, at + text_u16(font, at + 4),
                                             items->data[base].glyph);
                if (marked < 0 || based < 0) {
                    continue;
                }
                uint32_t classes = text_u16(font, at + 6);
                uint32_t marks = at + text_u16(font, at + 8), bases = at + text_u16(font, at + 10);
                uint32_t record = marks + 2 + 4 * (uint32_t)marked;
                uint32_t class = text_u16(font, record), anchor = 0, holder = bases;
                if (kind == 4) {
                    anchor = text_u16(font, bases + 2 + 2 * (classes * (uint32_t)based + class));
                } else {
                    // On a ligature: the letter it was on.
                    holder = bases + text_u16(font, bases + 2 + 2 * (uint32_t)based);
                    uint32_t parts = text_u16(font, holder);
                    uint32_t part = items->data[mark].part;
                    part = part > 0 && part <= parts ? part - 1 : parts - 1;
                    anchor = parts > 0
                                 ? text_u16(font, holder + 2 + 2 * (classes * part + class))
                                 : 0;
                }
                if (anchor == 0) {
                    continue;
                }
                double base_x, base_y, mark_x, mark_y;
                text_anchor(font, holder + anchor, &base_x, &base_y);
                text_anchor(font, marks + text_u16(font, record + 2), &mark_x, &mark_y);
                items->data[mark].x = (base_x - mark_x) / font->units_per_em;
                items->data[mark].y = (mark_y - base_y) / font->units_per_em;
                found = true;
            }
        }
    }
    free(wanted);
    return found;
}

// ----- Pictures: glyphs in color, and what the system draws -----------------------------

// A picture of a glyph: RGBA, not multiplied by its alpha, its box from the
// pen (y down from the baseline), in pixels.
typedef struct TextPicture {
    unsigned char *pixels;
    int32_t width, height;
    double left, top;
} TextPicture;

// `from` scaled to `scale` of its size, each pixel the mean of those it
// covers.
static void text_scaled(TextPicture *from, double scale) {
    int32_t width = (int32_t)ceil(from->width * scale), height = (int32_t)ceil(from->height * scale);
    width = width < 1 ? 1 : width;
    height = height < 1 ? 1 : height;
    unsigned char *pixels = calloc((size_t)width * height, 4);
    for (int32_t y = 0; y < height; y++) {
        for (int32_t x = 0; x < width; x++) {
            double left = x / scale, right = (x + 1) / scale;
            double top = y / scale, bottom = (y + 1) / scale;
            double sum[4] = {0, 0, 0, 0}, all = 0;
            for (int32_t row = (int32_t)top; row < bottom; row++) {
                double tall = fmin(bottom, row + 1) - fmax(top, row);
                for (int32_t column = (int32_t)left; column < right; column++) {
                    double part = tall * (fmin(right, column + 1) - fmax(left, column));
                    all += part;
                    if (row >= from->height || column >= from->width) {
                        continue;
                    }
                    const unsigned char *pixel =
                        from->pixels + ((size_t)row * from->width + column) * 4;
                    double alpha = part * pixel[3];
                    for (int channel = 0; channel < 3; channel++) {
                        sum[channel] += alpha * pixel[channel];
                    }
                    sum[3] += alpha;
                }
            }
            unsigned char *pixel = pixels + ((size_t)y * width + x) * 4;
            for (int channel = 0; sum[3] > 0 && channel < 3; channel++) {
                pixel[channel] = (unsigned char)(sum[channel] / sum[3] + 0.5);
            }
            pixel[3] = all > 0 ? (unsigned char)(sum[3] / all + 0.5) : 0;
        }
    }
    free(from->pixels);
    from->pixels = pixels;
    from->width = width;
    from->height = height;
    from->left *= scale;
    from->top *= scale;
}

// A glyph's picture in the font's CBLC and CBDT tables (Noto Color Emoji):
// a PNG in the largest size there is.
static bool text_bitmap(const GraphicsFont *font, int32_t glyph, double pixels_to_em,
                        TextPicture *picture) {
    uint32_t places = font->bitmap_places, best = 0, best_size = 0;
    uint32_t sizes = text_u32(font, places + 4);
    for (uint32_t index = 0; index < sizes && index < 64; index++) {
        uint32_t at = places + 8 + 48 * index;
        uint32_t size = (int64_t)at + 48 <= font->length ? font->info.data[at + 45] : 0;
        if (size > best_size && glyph >= (int32_t)text_u16(font, at + 40) &&
            glyph <= (int32_t)text_u16(font, at + 42)) {
            best = at;
            best_size = size;
        }
    }
    if (best == 0) {
        return false;
    }
    uint32_t tables = places + text_u32(font, best), count = text_u32(font, best + 8);
    for (uint32_t index = 0; index < count; index++) {
        uint32_t range = tables + 8 * index;
        int32_t first = (int32_t)text_u16(font, range);
        if (glyph < first || glyph > (int32_t)text_u16(font, range + 2)) {
            continue;
        }
        uint32_t table = tables + text_u32(font, range + 4), within = (uint32_t)(glyph - first);
        uint32_t format = text_u16(font, table), kind = text_u16(font, table + 2);
        uint32_t data = font->bitmaps + text_u32(font, table + 4), metrics = 0;
        uint32_t start = 0, end = 0;
        if (format == 1) {
            start = text_u32(font, table + 8 + 4 * within);
            end = text_u32(font, table + 12 + 4 * within);
        } else if (format == 3) {
            start = text_u16(font, table + 8 + 2 * within);
            end = text_u16(font, table + 10 + 2 * within);
        } else if (format == 2) {
            uint32_t size = text_u32(font, table + 8);
            metrics = table + 12;
            start = size * within;
            end = start + size;
        } else {
            return false;
        }
        data += start;
        uint32_t skipped = kind == 17 ? 5 : kind == 18 ? 8 : kind == 19 ? 0 : 1000;
        if (kind == 17 || kind == 18) {
            metrics = data;
        }
        uint32_t length = text_u32(font, data + skipped);
        if (end <= start || skipped == 1000 || metrics == 0 || (int64_t)length > font->length ||
            (int64_t)data + skipped + 4 + length > font->length) {
            return false;
        }
        int width = 0, height = 0, channels = 0;
        picture->pixels = stbi_load_from_memory(font->info.data + data + skipped + 4, (int)length,
                                                &width, &height, &channels, 4);
        if (picture->pixels == NULL) {
            return false;
        }
        picture->width = width;
        picture->height = height;
        picture->left = (signed char)font->info.data[metrics + 2];
        picture->top = -(double)(signed char)font->info.data[metrics + 3];
        text_scaled(picture, pixels_to_em / best_size);
        return true;
    }
    return false;
}

// Where the layers of a glyph are in the font's COLR table (Segoe UI
// Emoji): their number, 0 when it has none.
static uint32_t text_layers(const GraphicsFont *font, int32_t glyph, uint32_t *first) {
    uint32_t low = 0, high = font->layers != 0 ? text_u16(font, font->layers + 2) : 0;
    uint32_t bases = font->layers + text_u32(font, font->layers + 4);
    while (low < high) {
        uint32_t middle = (low + high) / 2, record = bases + 6 * middle;
        int32_t found = (int32_t)text_u16(font, record);
        if (found == glyph) {
            *first = font->layers + text_u32(font, font->layers + 8) + 4 * text_u16(font, record + 2);
            return text_u16(font, record + 4);
        }
        if (found < glyph) low = middle + 1; else high = middle;
    }
    return 0;
}

static bool text_layered(const GraphicsFont *font, int32_t glyph, double pixels_to_em,
                         TextPicture *picture) {
    uint32_t first = 0, count = text_layers(font, glyph, &first);
    float scale = stbtt_ScaleForMappingEmToPixels(&font->info, (float)pixels_to_em);
    int box[4] = {1 << 20, 1 << 20, -(1 << 20), -(1 << 20)};
    for (uint32_t layer = 0; layer < count; layer++) {
        int part[4] = {0, 0, 0, 0};
        if (!text_glyph_fits(font, (int32_t)text_u16(font, first + 4 * layer), 0)) {
            return false;
        }
        stbtt_GetGlyphBitmapBox(&font->info, (int)text_u16(font, first + 4 * layer), scale, scale,
                                &part[0], &part[1], &part[2], &part[3]);
        if (part[2] > part[0] && part[3] > part[1]) {
            box[0] = part[0] < box[0] ? part[0] : box[0];
            box[1] = part[1] < box[1] ? part[1] : box[1];
            box[2] = part[2] > box[2] ? part[2] : box[2];
            box[3] = part[3] > box[3] ? part[3] : box[3];
        }
    }
    int32_t width = box[2] - box[0], height = box[3] - box[1];
    if (count == 0 || width <= 0 || height <= 0 || width > 1024 || height > 1024) {
        return false;
    }
    uint32_t palette = font->palettes + text_u32(font, font->palettes + 8) +
                       4 * text_u16(font, font->palettes + 12);
    unsigned char *coverage = malloc((size_t)width * height);
    float *sum = calloc((size_t)width * height * 4, sizeof *sum);
    for (uint32_t layer = 0; layer < count; layer++) {
        int32_t shape = (int32_t)text_u16(font, first + 4 * layer);
        uint32_t color = text_u16(font, first + 4 * layer + 2);
        int left = 0, top = 0, right = 0, bottom = 0;
        stbtt_GetGlyphBitmapBox(&font->info, shape, scale, scale, &left, &top, &right, &bottom);
        if (right <= left || bottom <= top) {
            continue;
        }
        memset(coverage, 0, (size_t)width * height);
        stbtt_MakeGlyphBitmap(&font->info,
                              coverage + (size_t)(top - box[1]) * width + (left - box[0]),
                              right - left, bottom - top, width, scale, scale, shape);
        // Blue, green, red, alpha; 0xFFFF is the text's color, black here.
        unsigned char tint[4] = {0, 0, 0, 255};
        if (color != 0xFFFF && (int64_t)palette + 4 * color + 4 <= font->length) {
            memcpy(tint, font->info.data + palette + 4 * color, 4);
        }
        for (int32_t at = 0; at < width * height; at++) {
            float alpha = coverage[at] / 255.0f * tint[3] / 255.0f;
            for (int channel = 0; channel < 3; channel++) {
                sum[at * 4 + channel] =
                    sum[at * 4 + channel] * (1 - alpha) + tint[2 - channel] * alpha;
            }
            sum[at * 4 + 3] = sum[at * 4 + 3] * (1 - alpha) + alpha;
        }
    }
    picture->pixels = calloc((size_t)width * height, 4);
    for (int32_t at = 0; at < width * height; at++) {
        float alpha = sum[at * 4 + 3];
        for (int channel = 0; alpha > 0 && channel < 3; channel++) {
            picture->pixels[at * 4 + channel] =
                (unsigned char)fminf(sum[at * 4 + channel] / alpha + 0.5f, 255.0f);
        }
        picture->pixels[at * 4 + 3] = (unsigned char)(alpha * 255.0f + 0.5f);
    }
    free(coverage);
    free(sum);
    picture->width = width;
    picture->height = height;
    picture->left = box[0];
    picture->top = box[1];
    return true;
}

// The system draws characters itself: in a page, the browser; on macOS and
// iOS, CoreText. `text` in white, or in its own colors when it is an emoji,
// `pixels_to_em` tall. Gives how far it moves the pen, in pixels, and, when
// `picture` is not NULL, its picture.
#if defined(DESTRIER_WEB)
#define TEXT_SYSTEM_DRAWS 1
DESTRIER_WEB_IMPORT("text_drawn") int32_t destrier_web_text_drawn(
    const char *text, int32_t length, double pixels_to_em, int32_t backward, double *into);
DESTRIER_WEB_IMPORT("text_copy") void destrier_web_text_copy(unsigned char *into);

static double text_system_draws(const char *text, int64_t length, double pixels_to_em, bool backward,
                                TextPicture *picture) {
    // Its advance, left, top, width and height.
    double told[5] = {0, 0, 0, 0, 0};
    int32_t size = destrier_web_text_drawn(text, (int32_t)length, pixels_to_em, backward, told);
    if (picture != NULL && size > 0) {
        picture->pixels = malloc((size_t)size);
        destrier_web_text_copy(picture->pixels);
        picture->left = told[1];
        picture->top = told[2];
        picture->width = (int32_t)told[3];
        picture->height = (int32_t)told[4];
    }
    return told[0];
}
#elif defined(__APPLE__)
#define TEXT_SYSTEM_DRAWS 1
#include <CoreFoundation/CoreFoundation.h>
// CoreText and CoreGraphics are opened when first needed: programs do not
// link to them otherwise.
typedef struct {
    double x, y, width, height;
} TextBox;

static struct {
    bool tried, ready;
    void *(*font_for_language)(uint32_t kind, double size, CFStringRef language);
    void *(*line_create)(CFAttributedStringRef text);
    double (*line_bounds)(void *line, double *ascent, double *descent, double *leading);
    void (*line_draw)(void *line, void *context);
    void *(*space_create)(void);
    void *(*bitmap_create)(void *data, size_t width, size_t height, size_t bits, size_t row,
                           void *space, uint32_t info);
    void (*set_fill)(void *context, double red, double green, double blue, double alpha);
    void (*set_position)(void *context, double x, double y);
    void (*context_release)(void *context);
    CFStringRef font_key, color_key;
} text_apple;

static bool text_apple_ready(void) {
    if (text_apple.tried) {
        return text_apple.ready;
    }
    text_apple.tried = true;
    void *letters = dlopen("/System/Library/Frameworks/CoreText.framework/CoreText", RTLD_LAZY);
    void *shapes =
        dlopen("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics", RTLD_LAZY);
    if (letters == NULL || shapes == NULL) {
        return false;
    }
    *(void **)&text_apple.font_for_language = dlsym(letters, "CTFontCreateUIFontForLanguage");
    *(void **)&text_apple.line_create = dlsym(letters, "CTLineCreateWithAttributedString");
    *(void **)&text_apple.line_bounds = dlsym(letters, "CTLineGetTypographicBounds");
    *(void **)&text_apple.line_draw = dlsym(letters, "CTLineDraw");
    *(void **)&text_apple.space_create = dlsym(shapes, "CGColorSpaceCreateDeviceRGB");
    *(void **)&text_apple.bitmap_create = dlsym(shapes, "CGBitmapContextCreate");
    *(void **)&text_apple.set_fill = dlsym(shapes, "CGContextSetRGBFillColor");
    *(void **)&text_apple.set_position = dlsym(shapes, "CGContextSetTextPosition");
    *(void **)&text_apple.context_release = dlsym(shapes, "CGContextRelease");
    CFStringRef *font_key = dlsym(letters, "kCTFontAttributeName");
    CFStringRef *color_key = dlsym(letters, "kCTForegroundColorFromContextAttributeName");
    if (font_key == NULL || color_key == NULL) {
        return false;
    }
    text_apple.font_key = *font_key;
    text_apple.color_key = *color_key;
    text_apple.ready = text_apple.font_for_language != NULL && text_apple.line_create != NULL &&
                       text_apple.line_bounds != NULL && text_apple.line_draw != NULL &&
                       text_apple.space_create != NULL && text_apple.bitmap_create != NULL &&
                       text_apple.set_fill != NULL && text_apple.set_position != NULL &&
                       text_apple.context_release != NULL;
    return text_apple.ready;
}

static double text_system_draws(const char *text, int64_t length, double pixels_to_em, bool backward,
                                TextPicture *picture) {
    (void)backward;
    if (!text_apple_ready()) {
        return pixels_to_em / 2;
    }
    CFStringRef string = CFStringCreateWithBytes(NULL, (const UInt8 *)text, (CFIndex)length,
                                                 kCFStringEncodingUTF8, false);
    // 2: the system's font.
    void *font = text_apple.font_for_language(2, pixels_to_em, NULL);
    if (string == NULL || font == NULL) {
        if (string != NULL) CFRelease(string);
        if (font != NULL) CFRelease(font);
        return pixels_to_em / 2;
    }
    const void *keys[2] = {text_apple.font_key, text_apple.color_key};
    const void *values[2] = {font, kCFBooleanTrue};
    CFDictionaryRef looks =
        CFDictionaryCreate(NULL, keys, values, 2, &kCFTypeDictionaryKeyCallBacks,
                           &kCFTypeDictionaryValueCallBacks);
    CFAttributedStringRef styled = CFAttributedStringCreate(NULL, string, looks);
    void *line = text_apple.line_create(styled);
    double ascent = 0, descent = 0, leading = 0;
    double advance = text_apple.line_bounds(line, &ascent, &descent, &leading);
    if (picture != NULL && advance > 0) {
        // Room around it for what leans or hangs out of its box.
        int32_t room = (int32_t)ceil(pixels_to_em / 4);
        int32_t width = (int32_t)ceil(advance) + 2 * room;
        int32_t above = (int32_t)ceil(ascent) + room, height = above + (int32_t)ceil(descent) + room;
        unsigned char *pixels = calloc((size_t)width * height, 4);
        void *space = text_apple.space_create();
        // 1: the colors multiplied by the alpha, which comes last.
        void *context =
            text_apple.bitmap_create(pixels, width, height, 8, (size_t)width * 4, space, 1);
        if (context != NULL) {
            text_apple.set_fill(context, 1, 1, 1, 1);
            text_apple.set_position(context, room, height - above);
            text_apple.line_draw(line, context);
            text_apple.context_release(context);
        }
        CFRelease(space);
        for (int32_t at = 0; at < width * height; at++) {
            unsigned char *pixel = pixels + at * 4;
            for (int channel = 0; pixel[3] > 0 && channel < 3; channel++) {
                int whole = pixel[channel] * 255 / pixel[3];
                pixel[channel] = (unsigned char)(whole > 255 ? 255 : whole);
            }
        }
        *picture = (TextPicture){pixels, width, height, -room, -above};
    }
    CFRelease(line);
    CFRelease(styled);
    CFRelease(looks);
    CFRelease(font);
    CFRelease(string);
    return advance;
}
#else
#define TEXT_SYSTEM_DRAWS 0
static double text_system_draws(const char *text, int64_t length, double pixels_to_em, bool backward,
                                TextPicture *picture) {
    (void)text, (void)length, (void)pixels_to_em, (void)backward, (void)picture;
    return 0;
}
#endif

// The characters the system has drawn, each its number.
typedef struct TextDrawn {
    char *text;
    int64_t length;
    bool backward;
    double advance;  // in ems
} TextDrawn;

static struct {
    TextDrawn *data;
    int32_t count, capacity;
} text_drawn;

static int32_t text_drawn_as(const char *text, int64_t length, bool backward) {
    for (int32_t at = 0; at < text_drawn.count; at++) {
        TextDrawn *drawn = &text_drawn.data[at];
        if (drawn->length == length && drawn->backward == backward &&
            memcmp(drawn->text, text, (size_t)length) == 0) {
            return at;
        }
    }
    if (text_drawn.count == text_drawn.capacity) {
        text_drawn.capacity = text_drawn.capacity == 0 ? 64 : text_drawn.capacity * 2;
        text_drawn.data =
            realloc(text_drawn.data, (size_t)text_drawn.capacity * sizeof *text_drawn.data);
    }
    char *kept = malloc((size_t)length + 1);
    memcpy(kept, text, (size_t)length);
    kept[length] = '\0';
    double advance = text_system_draws(kept, length, 64, backward, NULL) / 64;
    text_drawn.data[text_drawn.count] = (TextDrawn){kept, length, backward, advance};
    return text_drawn.count++;
}

// Whether a glyph is a picture in colors, not an outline to fill.
static bool text_is_colored(const GraphicsFont *font, int32_t glyph) {
    uint32_t first = 0;
    return font->bitmap_places != 0 || text_layers(font, glyph, &first) > 0;
}

// The glyph `glyph` (of the font numbered `number`, or a picture the system
// draws) in the atlas as an image, for text of `size` units to the em; its
// box in ems times `*unit`. NULL when it shows nothing.
static const GraphicsGlyph *text_picture_glyph(const GraphicsFont *font, int32_t number,
                                               int32_t glyph, double size, bool crisp,
                                               double *unit) {
    // Crisp text takes it at its size; the rest one of a few, twice as
    // large as the text or more: drawn smaller, or on dense screens.
    double pixels = crisp ? fmin(size, 256) : size <= 16 || size > 512 ? 32 : size <= 32 ? 64 : 128;
    if (size < 1) {
        pixels = 128;  // metres, in 3D
    }
    *unit = size / pixels;
    int32_t key = number + 4096 * (262144 + (int32_t)pixels);
    GraphicsGlyph *slot = graphics_glyph_slot(key, glyph);
    if (slot->font >= 0 && slot->generation == graphics_atlas.generation) {
        return slot->width > 0 ? slot : NULL;
    }
    if (slot->font < 0) {
        graphics_glyphs.count++;
    }
    *slot = (GraphicsGlyph){.font = key, .glyph = glyph, .generation = graphics_atlas.generation};
    TextPicture picture = {0};
    if (number == TEXT_PICTURES) {
        const TextDrawn *drawn = &text_drawn.data[glyph];
        text_system_draws(drawn->text, drawn->length, pixels, drawn->backward, &picture);
    } else if (font->bitmap_places == 0 || !text_bitmap(font, glyph, pixels, &picture)) {
        text_layered(font, glyph, pixels, &picture);
    }
    if (picture.pixels == NULL || picture.width <= 0 || picture.height <= 0) {
        free(picture.pixels);
        return NULL;
    }
    int32_t width = picture.width, height = picture.height, x = 0, y = 0;
    // White or in color? Then pixels that are not seen take a color near
    // them, or it would darken the edges when smoothed.
    bool colored = false;
    for (int32_t at = 0; at < width * height && !colored; at++) {
        const unsigned char *pixel = picture.pixels + at * 4;
        colored = pixel[3] > 128 && (pixel[0] < 250 || pixel[1] < 250 || pixel[2] < 250);
    }
    unsigned char *pixels_of = malloc((size_t)width * height * 4);
    memcpy(pixels_of, picture.pixels, (size_t)width * height * 4);
    for (int32_t at = 0; at < width * height; at++) {
        unsigned char *pixel = pixels_of + at * 4;
        if (!colored) {
            pixel[0] = pixel[1] = pixel[2] = 255;
        } else if (pixel[3] == 0) {
            int32_t column = at % width, row = at / width, sum[4] = {0, 0, 0, 0};
            for (int32_t near = 0; near < 9; near++) {
                int32_t beside = column + near % 3 - 1, over = row + near / 3 - 1;
                if (beside >= 0 && beside < width && over >= 0 && over < height) {
                    const unsigned char *other = picture.pixels + (over * width + beside) * 4;
                    for (int channel = 0; other[3] > 0 && channel < 3; channel++) {
                        sum[channel] += other[channel];
                    }
                    sum[3] += other[3] > 0;
                }
            }
            for (int channel = 0; sum[3] > 0 && channel < 3; channel++) {
                pixel[channel] = (unsigned char)(sum[channel] / sum[3]);
            }
        }
    }
    free(picture.pixels);
    int32_t layer = 0;
    if (!graphics_atlas_place(width, height, &x, &y, &layer)) {
        free(pixels_of);
        return NULL;
    }
    slot->generation = graphics_atlas.generation;
    graphics_atlas_copy(pixels_of, width, height, x, y, layer);
    free(pixels_of);
    slot->x = x;
    slot->y = y;
    slot->layer = layer;
    slot->width = width;
    slot->height = height;
    slot->left = picture.left;
    slot->top = picture.top;
    slot->image = colored ? 2 : 1;
    return slot;
}

// ----- The system's fonts --------------------------------------------------------------------

// Not with DESTRIER_SYSTEM_FONTS=0, so that a test's text has the same
// widths on every computer.
static bool text_system_wanted(void) {
#ifdef DESTRIER_WEB
    return true;
#else
    static int wanted = -1;
    if (wanted < 0) {
        const char *given = getenv("DESTRIER_SYSTEM_FONTS");
        wanted = given == NULL || strcmp(given, "0") != 0;
    }
    return wanted != 0;
#endif
}

#if TEXT_SYSTEM_DRAWS
static int32_t text_system_font(int32_t character, bool emoji) {
    (void)character, (void)emoji;
    return text_system_wanted() ? TEXT_PICTURES : -1;
}
#else
#ifdef DESTRIER_WINDOWS
#include <windows.h>
#else
#include <dirent.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#endif

// The system's font files, the likeliest first; each opened when a
// character is looked for in it, and kept once it had one.
typedef struct TextFile {
    char *path;
    int rank;
    int32_t number;  // its font once kept, -1 before
    bool emoji;
} TextFile;

static struct {
    bool listed;
    TextFile *data;
    size_t count, capacity;
} text_files;

static bool text_ends(const char *name, const char *end) {
    size_t length = strlen(name), wanted = strlen(end);
    if (length < wanted) {
        return false;
    }
    for (size_t at = 0; at < wanted; at++) {
        char letter = name[length - wanted + at];
        if ((letter >= 'A' && letter <= 'Z' ? letter + 32 : letter) != end[at]) {
            return false;
        }
    }
    return true;
}

static void text_file_add(const char *folder, const char *name) {
    if (!text_ends(name, ".ttf") && !text_ends(name, ".otf") && !text_ends(name, ".ttc")) {
        return;
    }
    if (text_files.count == text_files.capacity) {
        text_files.capacity = text_files.capacity == 0 ? 128 : text_files.capacity * 2;
        text_files.data =
            realloc(text_files.data, text_files.capacity * sizeof *text_files.data);
    }
    size_t length = strlen(folder) + strlen(name) + 2;
    char *path = malloc(length);
    snprintf(path, length, "%s/%s", folder, name);
    bool emoji = strstr(name, "Emoji") != NULL || strcmp(name, "seguiemj.ttf") == 0;
    // Plain upright sans serif first, the styles of a family last.
    static const char *const known[] = {"segoeui.ttf", "NotoSans-Regular", "DejaVuSans.ttf",
                                        "arial.ttf",   "Roboto-Regular"};
    static const char *const styled[] = {"Bold",   "Italic", "Oblique", "Mono",  "Light",
                                         "Black",  "Thin",   "Condensed", "Medium", "Black"};
    int rank = 50;
    for (size_t at = 0; at < sizeof known / sizeof *known; at++) {
        if (strstr(name, known[at]) != NULL) {
            rank = (int)at;
        }
    }
    if (rank == 50) {
        rank -= strstr(name, "Sans") != NULL ? 20 : 0;
        rank -= strstr(name, "Regular") != NULL ? 10 : 0;
        rank += strstr(name, "Serif") != NULL ? 25 : 0;
        for (size_t at = 0; at < sizeof styled / sizeof *styled; at++) {
            rank += strstr(name, styled[at]) != NULL ? 30 : 0;
        }
    }
    text_files.data[text_files.count++] = (TextFile){path, rank, -1, emoji};
}

static int text_file_order(const void *one, const void *other) {
    const TextFile *left = one, *right = other;
    return left->rank != right->rank ? left->rank - right->rank : strcmp(left->path, right->path);
}

#ifdef DESTRIER_WINDOWS
static void text_folder_list(const char *folder, int depth) {
    (void)depth;
    char pattern[1100];
    snprintf(pattern, sizeof pattern, "%s\\*", folder);
    WIN32_FIND_DATAA found;
    HANDLE search = FindFirstFileA(pattern, &found);
    if (search == INVALID_HANDLE_VALUE) {
        return;
    }
    do {
        text_file_add(folder, found.cFileName);
    } while (FindNextFileA(search, &found));
    FindClose(search);
}
#else
static void text_folder_list(const char *folder, int depth) {
    DIR *open = opendir(folder);
    if (open == NULL) {
        return;
    }
    for (struct dirent *entry = readdir(open); entry != NULL; entry = readdir(open)) {
        if (entry->d_name[0] == '.') {
            continue;
        }
        char path[1024];
        struct stat about;
        if (snprintf(path, sizeof path, "%s/%s", folder, entry->d_name) >= (int)sizeof path ||
            stat(path, &about) != 0) {
            continue;
        }
        if (S_ISDIR(about.st_mode)) {
            if (depth < 5) {
                text_folder_list(path, depth + 1);
            }
        } else {
            text_file_add(folder, entry->d_name);
        }
    }
    closedir(open);
}
#endif

static void text_files_list(void) {
    if (text_files.listed) {
        return;
    }
    text_files.listed = true;
    char folder[1024];
#ifdef DESTRIER_WINDOWS
    const char *root = getenv("WINDIR");
    snprintf(folder, sizeof folder, "%s\\Fonts", root != NULL ? root : "C:\\Windows");
    text_folder_list(folder, 0);
    const char *home = getenv("LOCALAPPDATA");
    if (home != NULL) {
        snprintf(folder, sizeof folder, "%s\\Microsoft\\Windows\\Fonts", home);
        text_folder_list(folder, 0);
    }
#elif defined(__ANDROID__)
    snprintf(folder, sizeof folder, "/system/fonts");
    text_folder_list(folder, 0);
#else
    text_folder_list("/usr/share/fonts", 0);
    text_folder_list("/usr/local/share/fonts", 0);
    const char *home = getenv("HOME");
    if (home != NULL) {
        snprintf(folder, sizeof folder, "%s/.local/share/fonts", home);
        text_folder_list(folder, 0);
        snprintf(folder, sizeof folder, "%s/.fonts", home);
        text_folder_list(folder, 0);
    }
#endif
    if (text_files.count > 0) {
        qsort(text_files.data, text_files.count, sizeof *text_files.data, text_file_order);
    }
}

// A file's bytes, for as long as the program runs unless given back.
static const unsigned char *text_file_open(const char *path, int64_t *length) {
#ifdef DESTRIER_WINDOWS
    FILE *file = fopen(path, "rb");
    if (file == NULL) {
        return NULL;
    }
    fseek(file, 0, SEEK_END);
    long size = ftell(file);
    fseek(file, 0, SEEK_SET);
    unsigned char *bytes = size > 0 ? malloc((size_t)size) : NULL;
    if (bytes != NULL && fread(bytes, 1, (size_t)size, file) != (size_t)size) {
        free(bytes);
        bytes = NULL;
    }
    fclose(file);
    *length = size;
    return bytes;
#else
    int file = open(path, O_RDONLY | O_CLOEXEC);
    struct stat about;
    if (file < 0 || fstat(file, &about) != 0 || about.st_size <= 12) {
        if (file >= 0) close(file);
        return NULL;
    }
    void *bytes = mmap(NULL, (size_t)about.st_size, PROT_READ, MAP_PRIVATE, file, 0);
    close(file);
    *length = about.st_size;
    return bytes == MAP_FAILED ? NULL : bytes;
#endif
}

static void text_file_close(const unsigned char *bytes, int64_t length) {
#ifdef DESTRIER_WINDOWS
    (void)length;
    free((void *)bytes);
#else
    munmap((void *)bytes, (size_t)length);
#endif
}

// The number of a font of the system with `character`, -1 for none.
static int32_t text_file_with(TextFile *file, int32_t character) {
    if (file->number >= 0) {
        return stbtt_FindGlyphIndex(&graphics_fonts.fonts[file->number]->info, character) > 0
                   ? file->number
                   : -1;
    }
    int64_t length = 0;
    const unsigned char *bytes = text_file_open(file->path, &length);
    if (bytes == NULL) {
        return -1;
    }
    GraphicsFont *probe = calloc(1, sizeof *probe);
    probe->length = length;
    int offset = length < INT32_MAX ? stbtt_GetFontOffsetForIndex(bytes, 0) : -1;
    bool has = offset >= 0 && offset + 12 < length && text_font_read(probe, bytes, offset) &&
               stbtt_FindGlyphIndex(&probe->info, character) > 0;
    free(probe);
    if (has && graphics_fonts.count < TEXT_PICTURES) {
        GraphicsFont *font = graphics_font_add(NULL, bytes, length);
        // An emoji font whose colors it cannot read shows nothing.
        if (font->ok && (!file->emoji || font->bitmap_places != 0 || font->layers != 0)) {
            file->number = (int32_t)graphics_fonts.count - 1;
            return file->number;
        }
        return -1;
    }
    text_file_close(bytes, length);
    return -1;
}

// The fonts found for the characters looked for, -1 for those none has.
static struct {
    struct {
        int32_t character, font;
    } slots[1024];
} text_found;

static int32_t text_system_font(int32_t character, bool emoji) {
    int32_t key = character * 2 + (emoji ? 1 : 0) + 1;
    uint32_t slot = (uint32_t)key * 2654435761u >> 22;
    if (text_found.slots[slot].character == key) {
        return text_found.slots[slot].font;
    }
    if (!text_system_wanted()) {
        return -1;
    }
    text_files_list();
    int32_t font = -1;
    // Emoji in a font of emoji; the rest in any other, then there too.
    for (int pass = 0; pass < 2 && font < 0; pass++) {
        for (size_t at = 0; at < text_files.count && font < 0; at++) {
            if (text_files.data[at].emoji == (emoji == (pass == 0))) {
                font = text_file_with(&text_files.data[at], character);
            }
        }
    }
    text_found.slots[slot].character = key;
    text_found.slots[slot].font = font;
    return font;
}
#endif

// ----- From characters to glyphs --------------------------------------------------------------

// Whether `text` is glyphs one after another, all in `font`.
static bool graphics_text_is_plain(const GraphicsText *text) {
    GraphicsFont *font = text->font;
    // Letters set apart do not join, as in CSS.
    if (font->ligates && text->spacing == 0 && !text->crisp) {
        return false;
    }
    for (int64_t at = 0; at < text->length;) {
        if ((unsigned char)text->text[at] < 0x80) {
            at++;
            continue;
        }
        int32_t character = graphics_next_character(text->text, text->length, &at);
        if (graphics_glyph_of(font, character) == 0 || (character >= 0x590 && character < 0x900) ||
            (character >= 0x200B && (TEXT_IN(text_unseen, character) || TEXT_IN(text_emoji, character) ||
                                     text_class(character) == TEXT_R ||
                                     text_class(character) == TEXT_AL))) {
            return false;
        }
    }
    return true;
}

// How the letters of an Arabic text join: each one's form in `forms`.
static void text_joins(const int32_t *text, int64_t count, uint8_t *forms) {
    int64_t before = -1;
    bool open = false;  // the letter before joins the next
    for (int64_t at = 0; at < count; at++) {
        int32_t c = text[at];
        if (text_is_mark(c)) {
            continue;
        }
        bool arabic = (c >= 0x620 && c < 0x700) || (c >= 0x750 && c < 0x780) || (c >= 0x8A0 && c < 0x8CA);
        bool joins = c == 0x200D || (arabic && !TEXT_IN(text_joins_none, c));
        bool joins_next = joins && !TEXT_IN(text_joins_before, c);
        if (joins && open) {
            if (before >= 0) {
                forms[before] = forms[before] == TEXT_LAST ? TEXT_MIDDLE : TEXT_FIRST;
            }
            forms[at] = TEXT_LAST;
        } else if (arabic) {
            forms[at] = TEXT_ALONE;
        }
        before = arabic ? at : -1;
        open = joins_next;
    }
}

// How many characters from `at` make one emoji (0 for none there): with
// its variation, its skin, those it is joined to, a flag's two letters, a
// key's cap.
static int64_t text_emoji_at(const int32_t *text, int64_t count, int64_t at) {
    int32_t c = text[at], next = at + 1 < count ? text[at + 1] : 0;
    if ((c >= '0' && c <= '9') || c == '#' || c == '*') {
        int64_t cap = next == 0xFE0F ? at + 2 : at + 1;
        return cap < count && text[cap] == 0x20E3 ? cap + 1 - at : 0;
    }
    if (c < 0xA9 || next == 0xFE0E || (next != 0xFE0F && !TEXT_IN(text_emoji, c))) {
        return 0;
    }
    if (text_is_regional(c)) {
        return text_is_regional(next) ? 2 : 1;
    }
    int64_t end = at + 1;
    while (end < count) {
        int32_t follows = text[end];
        if (follows == 0xFE0F || (follows >= 0x1F3FB && follows <= 0x1F3FF) ||
            (follows >= 0xE0020 && follows <= 0xE007F)) {
            end++;
        } else if (follows == 0x200D && end + 1 < count && text[end + 1] > 0xFF) {
            end += 2;
        } else {
            break;
        }
    }
    return end - at;
}

static uint32_t text_script(int32_t c) {
    return c >= 0x590 && c < 0x600     ? text_tag("hebr")
           : c >= 0xFB1D && c < 0xFB50 ? text_tag("hebr")
           : c >= 0x600 && c < 0x900   ? text_tag("arab")
           : c >= 0xFB50 && c < 0xFEFF ? text_tag("arab")
           : c >= 0x370 && c < 0x400   ? text_tag("grek")
           : c >= 0x400 && c < 0x530   ? text_tag("cyrl")
           : c >= 0x3040 && c < 0x3100 ? text_tag("kana")
           : c >= 0x4E00 && c < 0xA000 ? text_tag("hani")
                                       : text_tag("latn");
}

// The one character for the Hebrew letter `c` with `mark`, 0 for none.
static int32_t text_pointed(int32_t c, int32_t mark) {
    if (mark == 0x5C1 || mark == 0x5C2) {
        return c == 0x5E9 ? 0xFB2A + mark - 0x5C1 : c == 0xFB49 ? 0xFB2C + mark - 0x5C1 : 0;
    }
    if (mark == 0x5BC) {
        if (c == 0xFB2A || c == 0xFB2B) {
            return c + 2;
        }
        // (No point in khet, final mem, final nun, ayin or final tsadi.)
        bool pointed = c >= 0x5D0 && c <= 0x5EA && c != 0x5D7 && c != 0x5DD && c != 0x5DF &&
                       c != 0x5E2 && c != 0x5E5;
        return pointed ? 0xFB30 + c - 0x5D0 : 0;
    }
    return mark == 0x5B9 && c == 0x5D5 ? 0xFB4B : 0;
}

// The glyphs of a run of characters of one font, one direction and one
// script, joined and placed, added to `items`.
static void text_shape(const int32_t *text, const uint8_t *forms, int64_t start, int64_t end,
                       int32_t number, uint8_t level, uint32_t script, bool joins, bool crisp,
                       double size, TextItems *items) {
    GraphicsFont *font = graphics_fonts.fonts[number];
    TextItems run = {0};
    int32_t letter = -1, letter_as = 0;  // the last letter's item, and what it is now
    for (int64_t at = start; at < end; at++) {
        int32_t c = level % 2 == 1 ? text_mirrored(text[at]) : text[at];
        TextItem item = {.font = number, .glyph = graphics_glyph_of(font, c), .first = (int32_t)at,
                         .count = 1, .character = text[at], .base = -1, .level = level,
                         .form = forms[at]};
        bool unseen = text[at] >= 0xAD && TEXT_IN(text_unseen, text[at]);
        // An emoji's parts are matched without its variation; the rest of
        // what is not seen counts (it keeps letters apart, or joins them).
        if (unseen && text[at] >= 0xFE00 && text[at] <= 0xFE0F) {
            if (run.count > 0) {
                run.data[run.count - 1].count++;
            } else {
                item.unseen = true;
                item.glyph = 0;
                text_insert(&run, run.count, item);
            }
            continue;
        }
        item.unseen = unseen;
        if (text_is_mark(c)) {
            int32_t whole = letter >= 0 ? text_pointed(letter_as, c) : 0;
            int32_t glyph = whole > 0 ? graphics_glyph_of(font, whole) : 0;
            if (glyph > 0) {
                run.data[letter].glyph = glyph;
                letter_as = whole;
                continue;
            }
        } else {
            letter = run.count;
            letter_as = c;
        }
        text_insert(&run, run.count, item);
    }
    static const char *const made[] = {"ccmp", "locl", NULL};
    static const char *const alone[] = {"isol", NULL}, *const last[] = {"fina", NULL};
    static const char *const middle[] = {"medi", NULL}, *const first[] = {"init", NULL};
    static const char *const wanted[] = {"rlig", "calt", "liga", "clig", NULL};
    static const char *const needed[] = {"rlig", NULL};
    text_features(font, script, made, 0, &run);
    if (script == text_tag("arab")) {
        text_features(font, script, alone, TEXT_ALONE, &run);
        text_features(font, script, last, TEXT_LAST, &run);
        text_features(font, script, middle, TEXT_MIDDLE, &run);
        text_features(font, script, first, TEXT_FIRST, &run);
    }
    text_features(font, script, joins ? wanted : needed, 0, &run);
    int32_t base = -1, offset = items->count;
    for (int32_t at = 0; at < run.count; at++) {
        TextItem *item = &run.data[at];
        if (item->unseen && item->count <= 1) {
            continue;
        }
        item->unseen = false;
        int advance = 0, bearing = 0;
        stbtt_GetGlyphHMetrics(&font->info, item->glyph, &advance, &bearing);
        if (text_is_mark(item->character) && base >= 0) {
            item->base = base + offset;
            if (!text_attach(font, script, &run, base, at)) {
                // No anchors: over the middle of its letter.
                int left = 0, top = 0, right = 0, bottom = 0;
                stbtt_GetGlyphBox(&font->info, item->glyph, &left, &top, &right, &bottom);
                item->x = run.data[base].advance / 2 - (left + right) / 2.0 / font->units_per_em;
            }
            continue;
        }
        item->advance = advance / font->units_per_em;
        if (base >= 0) {
            run.data[base].advance +=
                stbtt_GetGlyphKernAdvance(&font->info, run.data[base].glyph, item->glyph) /
                font->units_per_em;
        }
        base = at;
    }
    for (int32_t at = 0; at < run.count; at++) {
        if (crisp) {
            run.data[at].advance = round(run.data[at].advance * size) / size;
        }
        text_insert(items, items->count, run.data[at]);
    }
    free(run.data);
}

// A paragraph, ready to cut into lines.
typedef struct TextParagraph {
    TextItems items;
    int base;
    int32_t count;     // its characters
    int64_t *offsets;  // where each starts in the text, and where the last ends
} TextParagraph;

static TextParagraph text_paragraph(const GraphicsText *given, int64_t from, int64_t to) {
    TextParagraph made = {0};
    size_t room = (size_t)(to - from) + 1;
    int32_t *text = malloc(room * sizeof *text), *fonts = malloc(room * sizeof *fonts);
    uint8_t *levels = malloc(room), *forms = calloc(room, 1);
    made.offsets = malloc(room * sizeof *made.offsets);
    int64_t count = 0;
    for (int64_t at = from; at < to;) {
        made.offsets[count] = at;
        text[count++] = graphics_next_character(given->text, to, &at);
    }
    made.offsets[count] = to;
    made.count = (int32_t)count;
    text_levels(text, count, levels, &made.base);
    text_joins(text, count, forms);
    // The font of each character: the text's when it has it. Marks and what
    // is not seen go with the letter before.
    for (int64_t at = 0; at < count;) {
        int64_t emoji = text_emoji_at(text, count, at);
        if (emoji > 0) {
            int32_t font = text_system_font(text[at], true);
            // The text's own font, when it is one of emoji.
            if (text_is_colored(given->font, graphics_glyph_of(given->font, text[at]))) {
                font = given->font_number;
            }
            for (int64_t each = 0; each < emoji; each++) {
                fonts[at + each] = font >= 0 ? font : given->font_number;
                levels[at + each] = levels[at];
            }
            at += emoji;
            continue;
        }
        int32_t c = text[at];
        bool follows = at > 0 && (text_is_mark(c) || (c >= 0xAD && TEXT_IN(text_unseen, c)));
        if (c < 0x20 || graphics_glyph_of(given->font, c) > 0) {
            fonts[at] = given->font_number;
            // A mark with its letter, when the letter's font has it.
            if (follows && fonts[at - 1] != TEXT_PICTURES && fonts[at - 1] != fonts[at] &&
                graphics_glyph_of(graphics_fonts.fonts[fonts[at - 1]], c) > 0) {
                fonts[at] = fonts[at - 1];
            }
        } else if (follows) {
            fonts[at] = fonts[at - 1];
        } else {
            int32_t font = text_system_font(c, false);
            fonts[at] = font >= 0 ? font : given->font_number;
        }
        at++;
    }
    // Runs: one font, one direction, one script (digits and signs take the
    // script beside them).
    for (int64_t at = 0; at < count;) {
        int64_t end = at + 1;
        if (fonts[at] == TEXT_PICTURES) {
            // What the system draws: an emoji, a character of a script
            // without spaces, or a word.
            int64_t emoji = text_emoji_at(text, count, at);
            if (emoji > 0) {
                end = at + emoji;
            } else {
                bool wide = text_is_wide(text[at]);
                while (end < count && fonts[end] == TEXT_PICTURES && levels[end] == levels[at] &&
                       end - at < 64 && text_emoji_at(text, count, end) == 0 &&
                       (text_is_mark(text[end]) || (!wide && !text_is_wide(text[end])))) {
                    end++;
                }
            }
            const char *written = given->text + made.offsets[at];
            int32_t drawn = text_drawn_as(written, made.offsets[end] - made.offsets[at],
                                          levels[at] % 2 == 1);
            TextItem item = {.font = TEXT_PICTURES, .glyph = drawn, .first = (int32_t)at,
                             .count = (int32_t)(end - at), .character = text[at], .base = -1,
                             .level = levels[at], .advance = text_drawn.data[drawn].advance};
            if (given->crisp) {
                item.advance = round(item.advance * given->size) / given->size;
            }
            text_insert(&made.items, made.items.count, item);
            at = end;
            continue;
        }
        uint32_t script = 0;
        while (end <= count) {
            int32_t c = text[end - 1];
            int kind = text_class(c);
            if (kind == TEXT_L || kind == TEXT_R || kind == TEXT_AL) {
                uint32_t own = text_script(c);
                if (script != 0 && own != script) {
                    end--;
                    break;
                }
                script = own;
            }
            if (end == count || fonts[end] != fonts[at] || levels[end] != levels[at]) {
                break;
            }
            end++;
        }
        text_shape(text, forms, at, end, fonts[at], levels[at],
                   script != 0 ? script : text_tag("latn"), given->spacing == 0 && !given->crisp,
                   given->crisp, given->size, &made.items);
        at = end;
    }
    free(text);
    free(fonts);
    free(levels);
    free(forms);
    return made;
}

// A line of a paragraph: its items, and its width in ems without the
// spaces at its end.
typedef struct TextLine {
    int32_t start, end;
    double width;
} TextLine;

static double text_line_width(const TextItems *items, int32_t start, int32_t end, double spacing) {
    while (end > start && items->data[end - 1].character == ' ') {
        end--;
    }
    double width = 0;
    for (int32_t at = start; at < end; at++) {
        width += items->data[at].advance + (items->data[at].base < 0 ? spacing : 0);
    }
    return width;
}

// The line of `items` from `start`, no wider than `wrap` ems (0 for no
// end): cut after a space, between characters written without spaces, or,
// for a word wider than a line, before the one that does not fit.
static TextLine text_line(const TextItems *items, int32_t start, double wrap, double spacing) {
    int32_t cut = items->count, room = -1;
    double width = 0;
    for (int32_t at = start; wrap > 0 && at < items->count; at++) {
        const TextItem *item = &items->data[at];
        if (at > start && item->base < 0 && item->character != ' ' &&
            (text_is_wide(item->character) || text_is_wide(items->data[at - 1].character) ||
             items->data[at - 1].character == ' ')) {
            room = at;
        }
        width += item->advance + (item->base < 0 ? spacing : 0);
        if (width > wrap && at > start && item->character != ' ' && item->base < 0) {
            cut = room > start ? room : at;
            break;
        }
    }
    return (TextLine){start, cut, text_line_width(items, start, cut, spacing)};
}

// The items of a line in the order they are seen, from the left (rule L2):
// their indexes in `order`.
static void text_seen(const TextItems *items, const TextLine *line, int base, int32_t *order) {
    int32_t count = line->end - line->start, spaces = count;
    // The spaces that end it go the paragraph's way (L1).
    while (spaces > 0 && items->data[line->start + spaces - 1].character == ' ') {
        spaces--;
    }
    int highest = 0;
    uint8_t *levels = malloc((size_t)count + 1);
    for (int32_t at = 0; at < count; at++) {
        order[at] = line->start + at;
        levels[at] = at >= spaces ? (uint8_t)base : items->data[line->start + at].level;
        highest = levels[at] > highest ? levels[at] : highest;
    }
    for (int level = highest; level > 0; level--) {
        for (int32_t at = 0; at < count;) {
            if (levels[order[at] - line->start] < level) {
                at++;
                continue;
            }
            int32_t end = at;
            while (end < count && levels[order[end] - line->start] >= level) {
                end++;
            }
            for (int32_t low = at, high = end - 1; low < high; low++, high--) {
                int32_t kept = order[low];
                order[low] = order[high];
                order[high] = kept;
            }
            at = end;
        }
    }
    free(levels);
}

// As graphics_text_walk, for any text. `caret`: a character's number; the
// place before it goes to `*caret_x` (for a text of one line).
static void graphics_text_shaped(const GraphicsText *text, GraphicsGlyphAt glyph_at, void *context,
                                 double *width, double *height, int64_t caret, double *caret_x) {
    GraphicsFont *font = text->font;
    double size = text->size > 0 ? text->size : 1;
    double unit = text->size / font->units_per_em, spacing = text->spacing / size;
    double line_height = text->size * text->line_height;
    if (text->crisp) {
        line_height = fmax(round(line_height), 1.0);
    }
    double baseline =
        (line_height - (font->ascent - font->descent) * unit) / 2.0 + font->ascent * unit;
    typedef struct {
        TextParagraph paragraph;
        TextLine line;
        bool last;
    } Laid;
    Laid *lines = NULL;
    size_t count = 0, capacity = 0;
    double widest = 0;
    for (int64_t start = 0; start <= text->length;) {
        int64_t end = start;
        while (end < text->length && text->text[end] != '\n') {
            end++;
        }
        TextParagraph paragraph = text_paragraph(text, start, end);
        int32_t at = 0;
        do {
            if (count == capacity) {
                capacity = capacity == 0 ? 4 : capacity * 2;
                lines = realloc(lines, capacity * sizeof *lines);
            }
            TextLine line = text_line(&paragraph.items, at, text->wrap > 0 ? text->wrap / size : 0,
                                      spacing);
            widest = fmax(widest, line.width * text->size);
            at = line.end;
            while (at < paragraph.items.count && paragraph.items.data[at].character == ' ') {
                at++;
            }
            lines[count++] = (Laid){paragraph, line, at >= paragraph.items.count};
        } while (at < paragraph.items.count);
        start = end + 1;
    }
    *width = widest;
    *height = line_height * (double)count;
    double box = text->wrap > 0 ? text->wrap : widest;
    for (size_t index = 0; index < count && (glyph_at != NULL || caret_x != NULL); index++) {
        const TextItems *items = &lines[index].paragraph.items;
        const TextLine *line = &lines[index].line;
        int32_t shown = line->end - line->start;
        int32_t *order = malloc((size_t)(shown + 1) * sizeof *order);
        double *pens = calloc((size_t)items->count + 1, sizeof *pens);
        text_seen(items, line, lines[index].paragraph.base, order);
        double free_room = box - line->width * text->size;
        double pen = text->align == 1 ? free_room / 2.0 : text->align == 2 ? free_room : 0.0;
        double y = line_height * (double)index + baseline;
        // The spaces that end a line from right to left are at its left:
        // out of its box.
        for (int32_t at = 0; at < shown && items->data[order[at]].character == ' ' &&
                             order[at] >= line->start && lines[index].paragraph.base == 1 &&
                             caret_x == NULL;
             at++) {
            pen -= items->data[order[at]].advance * text->size + text->spacing;
        }
        if (text->crisp) {
            pen = floor(pen);
            y = round(y);
        }
        for (int32_t at = 0; at < shown; at++) {
            const TextItem *item = &items->data[order[at]];
            pens[order[at]] = pen;
            pen += item->advance * text->size + (item->base < 0 ? text->spacing : 0);
        }
        if (caret_x != NULL) {
            // Before a character: its left side, or its right one when it is
            // read from right to left; after the last, its other side.
            *caret_x = 0;
            for (int32_t at = line->start; at < line->end; at++) {
                const TextItem *item = &items->data[at];
                if (item->base >= 0 || item->count == 0 || caret < item->first) {
                    continue;
                }
                double part = fmin((double)(caret - item->first) / item->count, 1.0);
                double across = item->advance * text->size;
                *caret_x = pens[at] + across * (item->level % 2 == 1 ? 1.0 - part : part);
            }
        }
        for (int32_t at = line->start; glyph_at != NULL && !graphics_no_images && at < line->end;
             at++) {
            const TextItem *item = &items->data[at];
            const GraphicsFont *own =
                item->font == TEXT_PICTURES ? NULL : graphics_fonts.fonts[item->font];
            if (item->unseen || item->character == ' ' || item->character == '\t') {
                continue;
            }
            double glyph_unit = text->size / GRAPHICS_GLYPH_EM;
            const GraphicsGlyph *placed = NULL;
            if (own == NULL || text_is_colored(own, item->glyph)) {
                placed = text_picture_glyph(own, item->font, item->glyph, text->size, text->crisp,
                                            &glyph_unit);
            } else if (text->crisp) {
                placed = graphics_crisp_glyph(graphics_fonts.fonts[item->font], item->font,
                                              item->glyph, (int32_t)text->size);
                glyph_unit = 1;
            } else {
                placed = graphics_glyph(graphics_fonts.fonts[item->font], item->font, item->glyph);
            }
            if (placed == NULL) {
                continue;
            }
            double x = (item->base >= 0 && item->base < items->count ? pens[item->base] : pens[at]) +
                       item->x * text->size;
            double glyph_y = y + item->y * text->size;
            double box_at[5] = {x + placed->left * glyph_unit, glyph_y + placed->top * glyph_unit,
                                placed->width * glyph_unit, placed->height * glyph_unit, y};
            glyph_at(context, placed, box_at);
        }
        free(order);
        free(pens);
    }
    for (size_t index = 0; index < count; index++) {
        if (lines[index].last) {
            free(lines[index].paragraph.items.data);
            free(lines[index].paragraph.offsets);
        }
    }
    free(lines);
}
