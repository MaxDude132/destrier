// Regular expressions: a parser and a Pike virtual machine, so that matching
// takes time linear in the text whatever the pattern (no backtracking, so no
// backreferences). Spec item 147. Lookaround (spec item 250) stays linear:
// before a search, each lookahead and lookbehind is worked out once for every
// position of the text by a pass of its own (backward for lookahead, forward
// for lookbehind), and the search reads the answers as assertions.
//
// The engine part (up to "Runtime glue") stands alone: `build.rs` compiles it
// into `dst` with `DESTRIER_REGEX_ENGINE_ONLY`, so that the type checker
// reports a bad pattern written as a literal with the same parser the
// program uses. The rest is appended to `runtime/runtime.c`.
//
// Patterns use the syntax of RE2, Go and Rust: literals, `.`, classes
// (`[a-z]`, `[^0-9]`, `\d \w \s` and their capitals), groups (`( )`, `(?: )`,
// `(?<name> )`, `(?P<name> )`), alternation, the quantifiers `* + ? {n}
// {n,} {n,m}` and their lazy forms, anchors (`^ $ \A \z \b \B`), lookaround
// (`(?= )`, `(?! )`, `(?<= )`, `(?<! )`, whose groups capture nothing) and the flags
// `i` (ignore case), `m` (`^` and `$` at line ends), `s` (`.` matches `\n`)
// and `x` (spaces and `#` comments are ignored), as `(?i)` or `(?i: )`.
// Text is UTF-8 and matched character by character.

#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <stdio.h>

// Arrays on the stack of a size known only at run time (MSVC, which
// compiles this file into `dst` on Windows, has no variable-length arrays).
#ifdef _MSC_VER
#include <malloc.h>
#define REGEX_ON_STACK(type, count) ((type *)_alloca(sizeof(type) * (size_t)(count)))
#else
#define REGEX_ON_STACK(type, count) ((type *)__builtin_alloca(sizeof(type) * (size_t)(count)))
#endif

// The largest program a pattern may compile to, and the largest count in
// `{n,m}`: both keep matching fast and memory small.
#define REGEX_MAX_INSTRUCTIONS 30000
#define REGEX_MAX_REPEAT 1000
#define REGEX_MAX_GROUPS 1000

typedef struct RegexRange {
    uint32_t low;
    uint32_t high;
} RegexRange;

typedef struct RegexClass {
    RegexRange *ranges;
    int count;
    int capacity;
    bool negated;
    bool fold;
    // Whether each ASCII character is in the class, negation and case
    // folding included (filled once the pattern is compiled).
    uint64_t ascii[2];
} RegexClass;

enum {
    REGEX_CHAR,
    REGEX_ANY,          // any character
    REGEX_ANY_BUT_LINE, // any character but `\n`
    REGEX_CLASS,
    REGEX_MATCH,
    REGEX_JUMP,
    REGEX_SPLIT,        // try `x` first, then `y`
    REGEX_SAVE,
    REGEX_ASSERT,
};

enum {
    REGEX_TEXT_START,
    REGEX_TEXT_END,
    REGEX_LINE_START,
    REGEX_LINE_END,
    REGEX_WORD_BOUNDARY,
    REGEX_NOT_WORD_BOUNDARY,
};

// An assertion of code REGEX_LOOK + n holds where lookaround n does.
#define REGEX_LOOK 64
#define REGEX_MAX_LOOKS 100

// A lookahead or lookbehind: its own program, run over the whole text
// before a search (see `regex_looks_work_out`).
typedef struct RegexLook {
    struct RegexProgram *program;
    bool behind;
    bool negated;
} RegexLook;

typedef struct RegexInstruction {
    uint8_t op;
    bool fold;
    int x;
    int y;
    uint32_t code;
} RegexInstruction;

typedef struct RegexProgram {
    RegexInstruction *code;
    int length;
    RegexClass *classes;
    int class_count;
    int groups;      // capturing groups, not counting the whole match
    char **names;    // per group (1-based, index 0 unused): its name or NULL
    // What a search can skip to (filled once compiled): the bytes every
    // match starts with, or else, when `starts_known`, the bytes a match
    // can start with. A pattern that can match the empty text has neither.
    unsigned char *prefix;
    size_t prefix_length;
    bool starts_known;
    uint8_t starts[256];
    // Lookarounds, in the order they are worked out (inner ones first).
    RegexLook *looks;
    int look_count;
    // A lookaround's program uses its pattern's classes: it does not own
    // them.
    bool borrowed_classes;
    // The memory of the matching machine, kept from one search to the
    // next. A program is only used by one thread at a time (the runtime
    // keeps one per thread), so it can own it.
    struct RegexScratch *scratch;
} RegexProgram;

// ----- Characters ------------------------------------------------------------

static uint32_t regex_decode(const unsigned char *bytes, size_t available, size_t *length) {
    unsigned char first = bytes[0];
    size_t count = first < 0x80 ? 1 : first < 0xE0 ? 2 : first < 0xF0 ? 3 : 4;
    if (count > available) {
        count = available;
    }
    uint32_t code = count == 1 ? first : count == 2 ? first & 0x1F : count == 3 ? first & 0x0F
                                                                                 : first & 0x07;
    for (size_t index = 1; index < count; index++) {
        code = (code << 6) | (bytes[index] & 0x3F);
    }
    *length = count;
    return code;
}

// The character ending at `at` (which is not 0).
static uint32_t regex_previous(const unsigned char *text, size_t at) {
    size_t start = at - 1;
    while (start > 0 && at - start < 4 && (text[start] & 0xC0) == 0x80) {
        start--;
    }
    size_t length;
    return regex_decode(text + start, at - start, &length);
}

// The one-to-one case mapping `String.lowercase` and `uppercase` use: Latin,
// Greek and Cyrillic letters.
static uint32_t regex_case(uint32_t code, bool upper) {
    if (upper) {
        if ((code >= 'a' && code <= 'z') || (code >= 0xE0 && code <= 0xFE && code != 0xF7) ||
            (code >= 0x3B1 && code <= 0x3C9 && code != 0x3C2) || (code >= 0x430 && code <= 0x44F)) {
            return code - 0x20;
        }
        if (code >= 0x450 && code <= 0x45F) {
            return code - 0x50;
        }
        if (code >= 0x100 && code <= 0x17F && code != 0x130 && code != 0x131 && code != 0x138 &&
            code != 0x149 && code != 0x17F) {
            bool shifted = (code >= 0x139 && code <= 0x148) || (code >= 0x179 && code <= 0x17E);
            if (shifted ? (code % 2 == 0) : (code % 2 == 1)) {
                return code - 1;
            }
        }
        if (code == 0xFF) {
            return 0x178;
        }
        return code;
    }
    if (code == 0x178) {
        return 0xFF;
    }
    if ((code >= 'A' && code <= 'Z') || (code >= 0xC0 && code <= 0xDE && code != 0xD7) ||
        (code >= 0x391 && code <= 0x3A9 && code != 0x3A2) || (code >= 0x410 && code <= 0x42F)) {
        return code + 0x20;
    }
    if (code >= 0x400 && code <= 0x40F) {
        return code + 0x50;
    }
    if (code >= 0x100 && code <= 0x17F && code != 0x130 && code != 0x131 && code != 0x138 &&
        code != 0x149 && code != 0x17F) {
        bool shifted = (code >= 0x139 && code <= 0x148) || (code >= 0x179 && code <= 0x17E);
        if (shifted ? (code % 2 == 1) : (code % 2 == 0)) {
            return code + 1;
        }
    }
    return code;
}

// `\w`: `_`, digits, and the letters (and combining accents) of the main
// scripts.
static const RegexRange regex_letters[] = {
    {'0', '9'},       {'A', 'Z'},       {'_', '_'},       {'a', 'z'},
    {0xAA, 0xAA},     {0xB5, 0xB5},     {0xBA, 0xBA},     {0xC0, 0xD6},
    {0xD8, 0xF6},     {0xF8, 0x2FF},    {0x300, 0x36F},   {0x370, 0x373},
    {0x376, 0x377},   {0x37B, 0x37D},   {0x386, 0x386},   {0x388, 0x3FF},
    {0x400, 0x481},   {0x483, 0x52F},   {0x531, 0x556},   {0x561, 0x587},
    {0x591, 0x5C7},   {0x5D0, 0x5EA},   {0x610, 0x61A},   {0x620, 0x669},
    {0x66E, 0x6D3},   {0x900, 0x97F},   {0xE00, 0xE3A},   {0xE40, 0xE4E},
    {0x10A0, 0x10FF}, {0x1100, 0x11FF}, {0x1E00, 0x1FFF}, {0x3041, 0x3096},
    {0x30A1, 0x30FA}, {0x3400, 0x4DBF}, {0x4E00, 0x9FFF}, {0xAC00, 0xD7A3},
};

static bool regex_in(const RegexRange *ranges, size_t count, uint32_t code) {
    for (size_t index = 0; index < count; index++) {
        if (code >= ranges[index].low && code <= ranges[index].high) {
            return true;
        }
    }
    return false;
}

static bool regex_is_word(uint32_t code) {
    return regex_in(regex_letters, sizeof regex_letters / sizeof regex_letters[0], code);
}

// `\s`: ASCII white space and the Unicode spaces.
static const RegexRange regex_spaces[] = {
    {'\t', '\r'},     {' ', ' '},       {0x85, 0x85},     {0xA0, 0xA0},     {0x1680, 0x1680},
    {0x2000, 0x200A}, {0x2028, 0x2029}, {0x202F, 0x202F}, {0x205F, 0x205F}, {0x3000, 0x3000},
};

static bool regex_class_has(const RegexClass *class, uint32_t code) {
    bool found = regex_in(class->ranges, (size_t)class->count, code);
    if (!found && class->fold) {
        uint32_t lower = regex_case(code, false);
        uint32_t upper = regex_case(code, true);
        found = (lower != code && regex_in(class->ranges, (size_t)class->count, lower)) ||
                (upper != code && regex_in(class->ranges, (size_t)class->count, upper));
    }
    return found != class->negated;
}

// ----- Parsing -----------------------------------------------------------------

enum {
    NODE_EMPTY,
    NODE_CHAR,
    NODE_ANY,
    NODE_CLASS,
    NODE_CONCAT,
    NODE_ALTERNATE,
    NODE_GROUP,
    NODE_REPEAT,
    NODE_ASSERT,
    NODE_LOOK,
};

typedef struct RegexNode {
    int kind;
    bool fold;        // NODE_CHAR: ignore case
    bool dot_lines;   // NODE_ANY: also matches `\n`
    uint32_t code;    // NODE_CHAR; NODE_CLASS: index; NODE_ASSERT: kind
    int group;        // NODE_GROUP: its number, or 0 for `(?: )`
    int min;          // NODE_REPEAT
    int max;          // NODE_REPEAT: -1 for no limit
    bool greedy;
    bool behind;      // NODE_LOOK: lookbehind
    bool negated;     // NODE_LOOK: `(?! )` or `(?<! )`
    struct RegexNode **children;
    int count;
    int capacity;
} RegexNode;

typedef struct RegexFlags {
    bool fold;
    bool lines;
    bool dot_lines;
    bool extended;
} RegexFlags;

typedef struct RegexParser {
    const unsigned char *text;
    size_t length;
    size_t at;
    char *error;
    RegexProgram *program;
    int names_capacity;
    RegexNode **nodes;  // every node, to free them
    int node_count;
    int node_capacity;
    // The lookaround nodes, in the order they close.
    RegexNode **looks;
    int look_count;
    int look_capacity;
} RegexParser;

static void *regex_grow(void *items, int *capacity, int needed, size_t size) {
    if (needed <= *capacity) {
        return items;
    }
    int wanted = *capacity < 8 ? 8 : *capacity * 2;
    while (wanted < needed) {
        wanted *= 2;
    }
    void *grown = realloc(items, (size_t)wanted * size);
    if (grown == NULL) {
        abort();
    }
    *capacity = wanted;
    return grown;
}

// The position, in characters, of byte `at` of the pattern.
static size_t regex_character_at(const RegexParser *parser, size_t at) {
    size_t count = 0;
    for (size_t index = 0; index < at && index < parser->length; index++) {
        if ((parser->text[index] & 0xC0) != 0x80) {
            count++;
        }
    }
    return count;
}

// Records the first error, at byte `at` of the pattern.
static void regex_fail_at(RegexParser *parser, size_t at, const char *message) {
    if (parser->error != NULL) {
        return;
    }
    char buffer[256];
    snprintf(buffer, sizeof buffer, "%s (at character %zu)", message,
             regex_character_at(parser, at));
    parser->error = malloc(strlen(buffer) + 1);
    if (parser->error == NULL) {
        abort();
    }
    strcpy(parser->error, buffer);
}

static RegexNode *regex_node(RegexParser *parser, int kind) {
    RegexNode *node = calloc(1, sizeof(RegexNode));
    if (node == NULL) {
        abort();
    }
    node->kind = kind;
    parser->nodes = regex_grow(parser->nodes, &parser->node_capacity, parser->node_count + 1,
                               sizeof(RegexNode *));
    parser->nodes[parser->node_count++] = node;
    return node;
}

static void regex_add_child(RegexNode *node, RegexNode *child) {
    node->children =
        regex_grow(node->children, &node->capacity, node->count + 1, sizeof(RegexNode *));
    node->children[node->count++] = child;
}

static int regex_new_class(RegexParser *parser) {
    RegexProgram *program = parser->program;
    int capacity = program->class_count;
    // Classes are added one at a time: grow to exactly what is needed.
    RegexClass *grown = realloc(program->classes, (size_t)(capacity + 1) * sizeof(RegexClass));
    if (grown == NULL) {
        abort();
    }
    program->classes = grown;
    memset(&program->classes[capacity], 0, sizeof(RegexClass));
    program->class_count++;
    return capacity;
}

static void regex_class_add(RegexClass *class, uint32_t low, uint32_t high) {
    class->ranges =
        regex_grow(class->ranges, &class->capacity, class->count + 1, sizeof(RegexRange));
    class->ranges[class->count].low = low;
    class->ranges[class->count].high = high;
    class->count++;
}

static void regex_class_add_all(RegexClass *class, const RegexRange *ranges, size_t count,
                                bool negated) {
    if (!negated) {
        for (size_t index = 0; index < count; index++) {
            regex_class_add(class, ranges[index].low, ranges[index].high);
        }
        return;
    }
    // The ranges are sorted and apart: add the gaps between them.
    uint32_t next = 0;
    for (size_t index = 0; index < count; index++) {
        if (ranges[index].low > next) {
            regex_class_add(class, next, ranges[index].low - 1);
        }
        next = ranges[index].high + 1;
    }
    regex_class_add(class, next, 0x10FFFF);
}

static const RegexRange regex_digit_ranges[] = {{'0', '9'}};

// Adds the class an escape such as `\d` names; false when it names none.
static bool regex_class_escape(RegexClass *class, unsigned char letter) {
    switch (letter) {
    case 'd':
    case 'D':
        regex_class_add_all(class, regex_digit_ranges, 1, letter == 'D');
        return true;
    case 'w':
    case 'W':
        regex_class_add_all(class, regex_letters, sizeof regex_letters / sizeof regex_letters[0],
                            letter == 'W');
        return true;
    case 's':
    case 'S':
        regex_class_add_all(class, regex_spaces, sizeof regex_spaces / sizeof regex_spaces[0],
                            letter == 'S');
        return true;
    default:
        return false;
    }
}

static bool regex_at_end(const RegexParser *parser) {
    return parser->at >= parser->length;
}

static uint32_t regex_next_character(RegexParser *parser) {
    size_t length;
    uint32_t code = regex_decode(parser->text + parser->at, parser->length - parser->at, &length);
    parser->at += length;
    return code;
}

static int regex_hex_digit(unsigned char letter) {
    if (letter >= '0' && letter <= '9') {
        return letter - '0';
    }
    if (letter >= 'a' && letter <= 'f') {
        return letter - 'a' + 10;
    }
    if (letter >= 'A' && letter <= 'F') {
        return letter - 'A' + 10;
    }
    return -1;
}

// The character an escape stands for, after its `\`; `start` is where the
// `\` is. Returns false (with an error) when it is not one.
static bool regex_character_escape(RegexParser *parser, size_t start, uint32_t *code) {
    if (regex_at_end(parser)) {
        regex_fail_at(parser, start, "a `\\` ends the pattern");
        return false;
    }
    unsigned char letter = parser->text[parser->at];
    switch (letter) {
    case 'n':
        parser->at++;
        *code = '\n';
        return true;
    case 't':
        parser->at++;
        *code = '\t';
        return true;
    case 'r':
        parser->at++;
        *code = '\r';
        return true;
    case 'f':
        parser->at++;
        *code = '\f';
        return true;
    case 'v':
        parser->at++;
        *code = '\v';
        return true;
    case '0':
        parser->at++;
        *code = 0;
        return true;
    case 'x': {
        parser->at++;
        uint32_t value = 0;
        if (!regex_at_end(parser) && parser->text[parser->at] == '{') {
            parser->at++;
            int digits = 0;
            while (!regex_at_end(parser) && parser->text[parser->at] != '}') {
                int digit = regex_hex_digit(parser->text[parser->at]);
                if (digit < 0 || digits >= 6) {
                    regex_fail_at(parser, start, "`\\x{...}` takes 1 to 6 hexadecimal digits");
                    return false;
                }
                value = value * 16 + (uint32_t)digit;
                digits++;
                parser->at++;
            }
            if (regex_at_end(parser) || digits == 0) {
                regex_fail_at(parser, start, "`\\x{...}` takes 1 to 6 hexadecimal digits");
                return false;
            }
            parser->at++;
        } else {
            for (int count = 0; count < 2; count++) {
                int digit = regex_at_end(parser) ? -1 : regex_hex_digit(parser->text[parser->at]);
                if (digit < 0) {
                    regex_fail_at(parser, start, "`\\x` takes two hexadecimal digits, or `{...}`");
                    return false;
                }
                value = value * 16 + (uint32_t)digit;
                parser->at++;
            }
        }
        if (value > 0x10FFFF || (value >= 0xD800 && value <= 0xDFFF)) {
            regex_fail_at(parser, start, "not a Unicode character");
            return false;
        }
        *code = value;
        return true;
    }
    default:
        break;
    }
    if (letter >= '1' && letter <= '9') {
        regex_fail_at(parser, start,
                      "backreferences are not supported: they would make matching slower than "
                      "linear time");
        return false;
    }
    if ((letter >= 'a' && letter <= 'z') || (letter >= 'A' && letter <= 'Z')) {
        char message[64];
        snprintf(message, sizeof message, "unknown escape `\\%c`", letter);
        regex_fail_at(parser, start, message);
        return false;
    }
    // Any other character stands for itself: `\.`, `\\`, `\-`, `\ `...
    *code = regex_next_character(parser);
    return true;
}

static void regex_skip_extended(RegexParser *parser, const RegexFlags *flags) {
    if (!flags->extended) {
        return;
    }
    while (!regex_at_end(parser)) {
        unsigned char letter = parser->text[parser->at];
        if (letter == ' ' || letter == '\t' || letter == '\n' || letter == '\r' ||
            letter == '\f' || letter == '\v') {
            parser->at++;
        } else if (letter == '#') {
            while (!regex_at_end(parser) && parser->text[parser->at] != '\n') {
                parser->at++;
            }
        } else {
            break;
        }
    }
}

static RegexNode *regex_parse_alternation(RegexParser *parser, RegexFlags *flags, int depth);

static RegexNode *regex_parse_class(RegexParser *parser, const RegexFlags *flags) {
    size_t start = parser->at - 1;  // the `[`
    int index = regex_new_class(parser);
    RegexClass *class = &parser->program->classes[index];
    class->fold = flags->fold;
    if (!regex_at_end(parser) && parser->text[parser->at] == '^') {
        class->negated = true;
        parser->at++;
    }
    bool first = true;
    while (true) {
        if (regex_at_end(parser)) {
            regex_fail_at(parser, start, "a `[` is not closed by `]`");
            return NULL;
        }
        unsigned char letter = parser->text[parser->at];
        if (letter == ']' && !first) {
            parser->at++;
            break;
        }
        first = false;
        if (letter == '[' && parser->at + 1 < parser->length &&
            parser->text[parser->at + 1] == ':') {
            regex_fail_at(parser, parser->at,
                          "POSIX classes such as `[:alpha:]` are not supported; use `\\w`, `\\d`, "
                          "`\\s` or ranges");
            return NULL;
        }
        size_t item = parser->at;
        uint32_t low;
        if (letter == '\\') {
            parser->at++;
            if (!regex_at_end(parser)) {
                unsigned char escaped = parser->text[parser->at];
                // Re-fetch the class: adding ranges may have moved it.
                class = &parser->program->classes[index];
                if (regex_class_escape(class, escaped)) {
                    parser->at++;
                    continue;
                }
                if (escaped == 'b') {
                    parser->at++;
                    low = '\b';
                    goto have_low;
                }
            }
            if (!regex_character_escape(parser, item, &low)) {
                return NULL;
            }
        } else {
            low = regex_next_character(parser);
        }
    have_low:;
        uint32_t high = low;
        if (parser->at + 1 < parser->length && parser->text[parser->at] == '-' &&
            parser->text[parser->at + 1] != ']') {
            parser->at++;
            size_t high_start = parser->at;
            if (parser->text[parser->at] == '\\') {
                parser->at++;
                if (!regex_at_end(parser) &&
                    strchr("dDwWsS", parser->text[parser->at]) != NULL) {
                    regex_fail_at(parser, high_start, "a range cannot end with a class");
                    return NULL;
                }
                if (!regex_character_escape(parser, high_start, &high)) {
                    return NULL;
                }
            } else {
                high = regex_next_character(parser);
            }
            if (high < low) {
                regex_fail_at(parser, item, "a range's end comes before its start");
                return NULL;
            }
        }
        class = &parser->program->classes[index];
        regex_class_add(class, low, high);
    }
    RegexNode *node = regex_node(parser, NODE_CLASS);
    node->code = (uint32_t)index;
    return node;
}

// Reads flags such as `i`, `-s` or `im-x` up to `)` or `:`.
static bool regex_parse_flags(RegexParser *parser, RegexFlags *flags, size_t start) {
    bool off = false;
    bool any = false;
    while (!regex_at_end(parser)) {
        unsigned char letter = parser->text[parser->at];
        if (letter == ')' || letter == ':') {
            if (!any) {
                regex_fail_at(parser, start, "a `(?` group without flags");
                return false;
            }
            return true;
        }
        parser->at++;
        if (letter == '-' && !off) {
            off = true;
            continue;
        }
        bool *flag = letter == 'i'   ? &flags->fold
                     : letter == 'm' ? &flags->lines
                     : letter == 's' ? &flags->dot_lines
                     : letter == 'x' ? &flags->extended
                                     : NULL;
        if (flag == NULL) {
            if (letter == '=' || letter == '!' || letter == '<') {
                regex_fail_at(parser, start,
                              "lookaround goes right after `(?`, without flags: `(?=`, `(?!`, "
                              "`(?<=` or `(?<!`");
            } else {
                char message[64];
                snprintf(message, sizeof message,
                         "unknown flag `%c` (the flags are i, m, s and x)", letter);
                regex_fail_at(parser, parser->at - 1, message);
            }
            return false;
        }
        *flag = !off;
        any = true;
    }
    regex_fail_at(parser, start, "a `(` is not closed by `)`");
    return false;
}

static bool regex_add_name(RegexParser *parser, int group, size_t start) {
    // A name: a letter or `_`, then letters, digits or `_`, up to `>`.
    size_t name_start = parser->at;
    while (!regex_at_end(parser) && parser->text[parser->at] != '>') {
        unsigned char letter = parser->text[parser->at];
        bool fits = letter == '_' || (letter >= 'a' && letter <= 'z') ||
                    (letter >= 'A' && letter <= 'Z') ||
                    (parser->at > name_start && letter >= '0' && letter <= '9');
        if (!fits) {
            regex_fail_at(parser, parser->at,
                          "a group's name has letters, digits and `_`, and does not start with a "
                          "digit");
            return false;
        }
        parser->at++;
    }
    if (regex_at_end(parser)) {
        regex_fail_at(parser, start, "a group's name is not closed by `>`");
        return false;
    }
    size_t length = parser->at - name_start;
    if (length == 0) {
        regex_fail_at(parser, start, "a named group without a name");
        return false;
    }
    parser->at++;
    RegexProgram *program = parser->program;
    for (int other = 1; other < group; other++) {
        const char *name = program->names[other];
        if (name != NULL && strlen(name) == length &&
            memcmp(name, parser->text + name_start, length) == 0) {
            regex_fail_at(parser, start, "two groups have the same name");
            return false;
        }
    }
    char *name = malloc(length + 1);
    if (name == NULL) {
        abort();
    }
    memcpy(name, parser->text + name_start, length);
    name[length] = '\0';
    program->names[group] = name;
    return true;
}

static int regex_new_group(RegexParser *parser) {
    RegexProgram *program = parser->program;
    int group = ++program->groups;
    program->names =
        regex_grow(program->names, &parser->names_capacity, group + 1, sizeof(char *));
    program->names[0] = NULL;
    program->names[group] = NULL;
    return group;
}

static RegexNode *regex_parse_atom(RegexParser *parser, RegexFlags *flags, int depth) {
    size_t start = parser->at;
    unsigned char letter = parser->text[parser->at];
    if (letter == '(') {
        if (depth > 200) {
            regex_fail_at(parser, start, "groups are nested too deeply");
            return NULL;
        }
        parser->at++;
        int group = -1;
        RegexFlags inner = *flags;
        if (!regex_at_end(parser) && parser->text[parser->at] == '?') {
            parser->at++;
            bool ahead = !regex_at_end(parser) &&
                         (parser->text[parser->at] == '=' || parser->text[parser->at] == '!');
            bool behind = parser->at + 1 < parser->length && parser->text[parser->at] == '<' &&
                          (parser->text[parser->at + 1] == '=' ||
                           parser->text[parser->at + 1] == '!');
            if (ahead || behind) {
                parser->at += behind ? 1 : 0;
                bool negated = parser->text[parser->at] == '!';
                parser->at++;
                RegexNode *inside = regex_parse_alternation(parser, &inner, depth + 1);
                if (inside == NULL) {
                    return NULL;
                }
                if (regex_at_end(parser) || parser->text[parser->at] != ')') {
                    regex_fail_at(parser, start, "a `(` is not closed by `)`");
                    return NULL;
                }
                parser->at++;
                if (parser->look_count >= REGEX_MAX_LOOKS) {
                    regex_fail_at(parser, start, "a pattern has at most 100 lookarounds");
                    return NULL;
                }
                RegexNode *node = regex_node(parser, NODE_LOOK);
                node->behind = behind;
                node->negated = negated;
                node->code = (uint32_t)parser->look_count;
                regex_add_child(node, inside);
                parser->looks = regex_grow(parser->looks, &parser->look_capacity,
                                           parser->look_count + 1, sizeof(RegexNode *));
                parser->looks[parser->look_count++] = node;
                return node;
            }
            if (!regex_at_end(parser) &&
                (parser->text[parser->at] == '<' ||
                 (parser->text[parser->at] == 'P' && parser->at + 1 < parser->length &&
                  parser->text[parser->at + 1] == '<'))) {
                parser->at += parser->text[parser->at] == 'P' ? 2 : 1;
                group = regex_new_group(parser);
                if (group > REGEX_MAX_GROUPS) {
                    regex_fail_at(parser, start, "a pattern has at most 1000 groups");
                    return NULL;
                }
                if (!regex_add_name(parser, group, start)) {
                    return NULL;
                }
            } else {
                if (!regex_parse_flags(parser, &inner, start)) {
                    return NULL;
                }
                if (parser->text[parser->at] == ')') {
                    // `(?i)`: the flags hold for the rest of the group
                    // around it.
                    parser->at++;
                    *flags = inner;
                    return regex_node(parser, NODE_EMPTY);
                }
                parser->at++;  // `:`
                group = 0;
            }
        } else {
            group = regex_new_group(parser);
            if (group > REGEX_MAX_GROUPS) {
                regex_fail_at(parser, start, "a pattern has at most 1000 groups");
                return NULL;
            }
        }
        RegexNode *inside = regex_parse_alternation(parser, &inner, depth + 1);
        if (inside == NULL) {
            return NULL;
        }
        if (regex_at_end(parser) || parser->text[parser->at] != ')') {
            regex_fail_at(parser, start, "a `(` is not closed by `)`");
            return NULL;
        }
        parser->at++;
        RegexNode *node = regex_node(parser, NODE_GROUP);
        node->group = group;
        regex_add_child(node, inside);
        return node;
    }
    parser->at++;
    switch (letter) {
    case '.': {
        RegexNode *node = regex_node(parser, NODE_ANY);
        node->dot_lines = flags->dot_lines;
        return node;
    }
    case '^': {
        RegexNode *node = regex_node(parser, NODE_ASSERT);
        node->code = flags->lines ? REGEX_LINE_START : REGEX_TEXT_START;
        return node;
    }
    case '$': {
        RegexNode *node = regex_node(parser, NODE_ASSERT);
        node->code = flags->lines ? REGEX_LINE_END : REGEX_TEXT_END;
        return node;
    }
    case '[':
        return regex_parse_class(parser, flags);
    case ')':
        regex_fail_at(parser, start, "a `)` without its `(`");
        return NULL;
    case '*':
    case '+':
    case '?':
        regex_fail_at(parser, start, "a quantifier with nothing before it to repeat");
        return NULL;
    case '{':
        regex_fail_at(parser, start,
                      "a `{` with nothing before it to repeat (write `\\{` for the character)");
        return NULL;
    case '\\': {
        if (!regex_at_end(parser)) {
            unsigned char escaped = parser->text[parser->at];
            int assertion = escaped == 'A'   ? REGEX_TEXT_START
                            : escaped == 'z' ? REGEX_TEXT_END
                            : escaped == 'b' ? REGEX_WORD_BOUNDARY
                            : escaped == 'B' ? REGEX_NOT_WORD_BOUNDARY
                                             : -1;
            if (assertion >= 0) {
                parser->at++;
                RegexNode *node = regex_node(parser, NODE_ASSERT);
                node->code = (uint32_t)assertion;
                return node;
            }
            if (strchr("dDwWsS", escaped) != NULL) {
                parser->at++;
                int index = regex_new_class(parser);
                regex_class_escape(&parser->program->classes[index], escaped);
                RegexNode *node = regex_node(parser, NODE_CLASS);
                node->code = (uint32_t)index;
                return node;
            }
            if (escaped == 'Z') {
                regex_fail_at(parser, start, "`\\Z` is not supported; `\\z` ends the text");
                return NULL;
            }
        }
        uint32_t code;
        if (!regex_character_escape(parser, start, &code)) {
            return NULL;
        }
        RegexNode *node = regex_node(parser, NODE_CHAR);
        node->code = code;
        node->fold = flags->fold;
        return node;
    }
    default: {
        parser->at = start;
        RegexNode *node = regex_node(parser, NODE_CHAR);
        node->code = regex_next_character(parser);
        node->fold = flags->fold;
        return node;
    }
    }
}

// Reads digits for `{n,m}`; -1 when there are none.
static int regex_parse_count(RegexParser *parser) {
    int value = -1;
    while (!regex_at_end(parser) && parser->text[parser->at] >= '0' &&
           parser->text[parser->at] <= '9') {
        int digit = parser->text[parser->at] - '0';
        value = value < 0 ? digit : value * 10 + digit;
        if (value > 100000) {
            value = 100000;
        }
        parser->at++;
    }
    return value;
}

static RegexNode *regex_parse_repeat(RegexParser *parser, RegexFlags *flags, int depth) {
    RegexNode *atom = regex_parse_atom(parser, flags, depth);
    if (atom == NULL) {
        return NULL;
    }
    while (true) {
        regex_skip_extended(parser, flags);
        if (regex_at_end(parser)) {
            return atom;
        }
        size_t start = parser->at;
        unsigned char letter = parser->text[parser->at];
        int min;
        int max;
        if (letter == '*') {
            min = 0;
            max = -1;
            parser->at++;
        } else if (letter == '+') {
            min = 1;
            max = -1;
            parser->at++;
        } else if (letter == '?') {
            min = 0;
            max = 1;
            parser->at++;
        } else if (letter == '{') {
            parser->at++;
            min = regex_parse_count(parser);
            max = min;
            if (!regex_at_end(parser) && parser->text[parser->at] == ',') {
                parser->at++;
                max = regex_parse_count(parser);
            }
            if (min < 0 || regex_at_end(parser) || parser->text[parser->at] != '}') {
                regex_fail_at(parser, start,
                              "a repetition is written `{n}`, `{n,}` or `{n,m}` (write `\\{` for "
                              "the character)");
                return NULL;
            }
            parser->at++;
            if (min > REGEX_MAX_REPEAT || max > REGEX_MAX_REPEAT) {
                regex_fail_at(parser, start, "a repetition counts at most to 1000");
                return NULL;
            }
            if (max >= 0 && max < min) {
                regex_fail_at(parser, start, "in `{n,m}`, `m` is smaller than `n`");
                return NULL;
            }
        } else {
            return atom;
        }
        if (atom->kind == NODE_ASSERT || atom->kind == NODE_EMPTY) {
            regex_fail_at(parser, start, "a quantifier with nothing before it to repeat");
            return NULL;
        }
        bool greedy = true;
        if (!regex_at_end(parser) && parser->text[parser->at] == '?') {
            greedy = false;
            parser->at++;
        } else if (!regex_at_end(parser) && parser->text[parser->at] == '+') {
            regex_fail_at(parser, parser->at,
                          "possessive quantifiers such as `a*+` are not supported");
            return NULL;
        }
        if (atom->kind == NODE_REPEAT) {
            regex_fail_at(parser, start,
                          "a quantifier right after another (put the first in `(?: )`)");
            return NULL;
        }
        RegexNode *node = regex_node(parser, NODE_REPEAT);
        node->min = min;
        node->max = max;
        node->greedy = greedy;
        regex_add_child(node, atom);
        atom = node;
    }
}

static RegexNode *regex_parse_concatenation(RegexParser *parser, RegexFlags *flags, int depth) {
    RegexNode *node = regex_node(parser, NODE_CONCAT);
    while (true) {
        regex_skip_extended(parser, flags);
        if (regex_at_end(parser) || parser->text[parser->at] == '|' ||
            parser->text[parser->at] == ')') {
            return node;
        }
        RegexNode *item = regex_parse_repeat(parser, flags, depth);
        if (item == NULL) {
            return NULL;
        }
        regex_add_child(node, item);
    }
}

static RegexNode *regex_parse_alternation(RegexParser *parser, RegexFlags *flags, int depth) {
    RegexNode *first = regex_parse_concatenation(parser, flags, depth);
    if (first == NULL || regex_at_end(parser) || parser->text[parser->at] != '|') {
        return first;
    }
    RegexNode *node = regex_node(parser, NODE_ALTERNATE);
    regex_add_child(node, first);
    while (!regex_at_end(parser) && parser->text[parser->at] == '|') {
        parser->at++;
        // Each branch starts with the flags in force at the `|`... as RE2
        // does, flags set in one branch carry into the next.
        RegexNode *next = regex_parse_concatenation(parser, flags, depth);
        if (next == NULL) {
            return NULL;
        }
        regex_add_child(node, next);
    }
    return node;
}

// ----- Compiling ---------------------------------------------------------------

typedef struct RegexCompiler {
    RegexProgram *program;
    int capacity;
    bool too_large;
    // For a lookaround's program: no captures, and for a lookahead (run
    // backward) its parts in reverse order.
    bool no_saves;
    bool reversed;
} RegexCompiler;

static int regex_emit(RegexCompiler *compiler, uint8_t op) {
    RegexProgram *program = compiler->program;
    if (program->length >= REGEX_MAX_INSTRUCTIONS) {
        compiler->too_large = true;
        return program->length > 0 ? program->length - 1 : 0;
    }
    program->code = regex_grow(program->code, &compiler->capacity, program->length + 1,
                               sizeof(RegexInstruction));
    RegexInstruction *instruction = &program->code[program->length];
    memset(instruction, 0, sizeof *instruction);
    instruction->op = op;
    return program->length++;
}

static void regex_compile_node(RegexCompiler *compiler, const RegexNode *node);

static void regex_compile_node(RegexCompiler *compiler, const RegexNode *node) {
    if (compiler->too_large) {
        return;
    }
    switch (node->kind) {
    case NODE_EMPTY:
        return;
    case NODE_CHAR: {
        int at = regex_emit(compiler, REGEX_CHAR);
        uint32_t code = node->code;
        bool fold = node->fold && (regex_case(code, false) != code || regex_case(code, true) != code);
        compiler->program->code[at].code = fold ? regex_case(code, false) : code;
        compiler->program->code[at].fold = fold;
        return;
    }
    case NODE_ANY:
        regex_emit(compiler, node->dot_lines ? REGEX_ANY : REGEX_ANY_BUT_LINE);
        return;
    case NODE_CLASS: {
        int at = regex_emit(compiler, REGEX_CLASS);
        compiler->program->code[at].code = node->code;
        return;
    }
    case NODE_ASSERT: {
        int at = regex_emit(compiler, REGEX_ASSERT);
        compiler->program->code[at].code = node->code;
        return;
    }
    case NODE_CONCAT:
        for (int index = 0; index < node->count; index++) {
            int which = compiler->reversed ? node->count - 1 - index : index;
            regex_compile_node(compiler, node->children[which]);
        }
        return;
    case NODE_LOOK: {
        int at = regex_emit(compiler, REGEX_ASSERT);
        compiler->program->code[at].code = REGEX_LOOK + node->code;
        return;
    }
    case NODE_ALTERNATE: {
        // split L1, next; L1: first; jump end; next: split L2, ...
        int *jumps = REGEX_ON_STACK(int, node->count);
        for (int index = 0; index < node->count; index++) {
            if (index + 1 < node->count) {
                int split = regex_emit(compiler, REGEX_SPLIT);
                compiler->program->code[split].x = compiler->program->length;
                regex_compile_node(compiler, node->children[index]);
                jumps[index] = regex_emit(compiler, REGEX_JUMP);
                if (compiler->too_large) {
                    return;
                }
                compiler->program->code[split].y = compiler->program->length;
            } else {
                regex_compile_node(compiler, node->children[index]);
                jumps[index] = -1;
            }
        }
        if (compiler->too_large) {
            return;
        }
        for (int index = 0; index + 1 < node->count; index++) {
            compiler->program->code[jumps[index]].x = compiler->program->length;
        }
        return;
    }
    case NODE_GROUP: {
        if (node->group > 0 && !compiler->no_saves) {
            int save = regex_emit(compiler, REGEX_SAVE);
            compiler->program->code[save].x = node->group * 2;
        }
        regex_compile_node(compiler, node->children[0]);
        if (node->group > 0 && !compiler->no_saves) {
            int save = regex_emit(compiler, REGEX_SAVE);
            compiler->program->code[save].x = node->group * 2 + 1;
        }
        return;
    }
    case NODE_REPEAT: {
        const RegexNode *child = node->children[0];
        for (int count = 0; count < node->min; count++) {
            regex_compile_node(compiler, child);
        }
        if (node->max < 0) {
            // loop: split body, after; body; jump loop
            int loop = regex_emit(compiler, REGEX_SPLIT);
            int body = compiler->program->length;
            regex_compile_node(compiler, child);
            int jump = regex_emit(compiler, REGEX_JUMP);
            if (compiler->too_large) {
                return;
            }
            compiler->program->code[jump].x = loop;
            int after = compiler->program->length;
            compiler->program->code[loop].x = node->greedy ? body : after;
            compiler->program->code[loop].y = node->greedy ? after : body;
            return;
        }
        // `{n,m}`: m - n nested optional copies, each skipping to the end.
        int extra = node->max - node->min;
        int *splits = REGEX_ON_STACK(int, extra > 0 ? extra : 1);
        for (int count = 0; count < extra; count++) {
            splits[count] = regex_emit(compiler, REGEX_SPLIT);
            int body = compiler->program->length;
            regex_compile_node(compiler, child);
            if (compiler->too_large) {
                return;
            }
            compiler->program->code[splits[count]].x = body;
        }
        int after = compiler->program->length;
        for (int count = 0; count < extra; count++) {
            RegexInstruction *split = &compiler->program->code[splits[count]];
            int body = split->x;
            split->x = node->greedy ? body : after;
            split->y = node->greedy ? after : body;
        }
        return;
    }
    default:
        return;
    }
}

// ----- What a search can skip -------------------------------------------------

typedef struct RegexScratch RegexScratch;
static void regex_scratch_free(RegexScratch *scratch);

// The UTF-8 bytes of `code` into `out` (4 bytes of room); gives how many.
static size_t regex_encode(uint32_t code, unsigned char *out) {
    if (code < 0x80) {
        out[0] = (unsigned char)code;
        return 1;
    }
    if (code < 0x800) {
        out[0] = (unsigned char)(0xC0 | (code >> 6));
        out[1] = (unsigned char)(0x80 | (code & 0x3F));
        return 2;
    }
    if (code < 0x10000) {
        out[0] = (unsigned char)(0xE0 | (code >> 12));
        out[1] = (unsigned char)(0x80 | ((code >> 6) & 0x3F));
        out[2] = (unsigned char)(0x80 | (code & 0x3F));
        return 3;
    }
    out[0] = (unsigned char)(0xF0 | (code >> 18));
    out[1] = (unsigned char)(0x80 | ((code >> 12) & 0x3F));
    out[2] = (unsigned char)(0x80 | ((code >> 6) & 0x3F));
    out[3] = (unsigned char)(0x80 | (code & 0x3F));
    return 4;
}

// Adds to `starts` the first byte of `code` in UTF-8.
static void regex_add_start(uint8_t *starts, uint32_t code) {
    unsigned char bytes[4];
    regex_encode(code, bytes);
    starts[bytes[0]] = 1;
}

// Fills the bytes a match can start with; false when it can start with any
// character or match the empty text.
static bool regex_find_starts(const RegexProgram *program, uint8_t *starts) {
    bool *seen = calloc((size_t)program->length, sizeof(bool));
    int *stack = malloc((size_t)(program->length + 1) * sizeof(int));
    if (seen == NULL || stack == NULL) {
        abort();
    }
    bool known = true;
    int top = 0;
    stack[top++] = 0;
    while (top > 0 && known) {
        int pc = stack[--top];
        if (pc < 0 || pc >= program->length || seen[pc]) {
            continue;
        }
        seen[pc] = true;
        const RegexInstruction *instruction = &program->code[pc];
        switch (instruction->op) {
        case REGEX_JUMP:
            stack[top++] = instruction->x;
            break;
        case REGEX_SPLIT:
            stack[top++] = instruction->y;
            stack[top++] = instruction->x;
            break;
        case REGEX_SAVE:
        case REGEX_ASSERT:
            // An assertion only removes starts: going past it keeps the
            // set wide enough.
            stack[top++] = pc + 1;
            break;
        case REGEX_CHAR:
            regex_add_start(starts, instruction->code);
            if (instruction->fold) {
                regex_add_start(starts, regex_case(instruction->code, true));
            }
            break;
        case REGEX_CLASS: {
            const RegexClass *class = &program->classes[instruction->code];
            for (int code = 0; code < 128; code++) {
                if (class->ascii[code >> 6] >> (code & 63) & 1) {
                    starts[code] = 1;
                }
            }
            // Any character past ASCII may be in it: every lead byte.
            for (int byte = 0xC0; byte < 0x100; byte++) {
                starts[byte] = 1;
            }
            break;
        }
        default:
            // Any character, or the end of the match.
            known = false;
            break;
        }
    }
    free(seen);
    free(stack);
    return known;
}

// Works out what searches with `program` can skip, and the classes' ASCII
// tables.
static void regex_analyze(RegexProgram *program) {
    for (int index = 0; index < program->class_count; index++) {
        RegexClass *class = &program->classes[index];
        class->ascii[0] = class->ascii[1] = 0;
        for (uint32_t code = 0; code < 128; code++) {
            if (regex_class_has(class, code)) {
                class->ascii[code >> 6] |= (uint64_t)1 << (code & 63);
            }
        }
    }
    // The characters every match starts with: the first instructions, up
    // to the first that can branch, test or take more than one character.
    size_t room = 0;
    for (int pc = 0; pc < program->length;) {
        const RegexInstruction *instruction = &program->code[pc];
        if (instruction->op == REGEX_SAVE) {
            pc++;
        } else if (instruction->op == REGEX_JUMP) {
            if (instruction->x <= pc) {
                break;
            }
            pc = instruction->x;
        } else if (instruction->op == REGEX_CHAR && !instruction->fold) {
            if (program->prefix_length + 4 > room) {
                room = room == 0 ? 16 : room * 2;
                program->prefix = realloc(program->prefix, room);
                if (program->prefix == NULL) {
                    abort();
                }
            }
            program->prefix_length +=
                regex_encode(instruction->code, program->prefix + program->prefix_length);
            pc++;
        } else {
            break;
        }
    }
    if (program->prefix_length == 0) {
        memset(program->starts, 0, sizeof program->starts);
        int count = 0;
        if (regex_find_starts(program, program->starts)) {
            for (int byte = 0; byte < 256; byte++) {
                count += program->starts[byte];
            }
        }
        // Skipping pays only when most bytes cannot start a match.
        program->starts_known = count > 0 && count <= 160;
    }
}

void destrier_regex_free(RegexProgram *program) {
    if (program == NULL) {
        return;
    }
    free(program->code);
    if (!program->borrowed_classes) {
        for (int index = 0; index < program->class_count; index++) {
            free(program->classes[index].ranges);
        }
        free(program->classes);
    }
    for (int index = 0; index < program->look_count; index++) {
        destrier_regex_free(program->looks[index].program);
    }
    free(program->looks);
    if (program->names != NULL) {
        for (int group = 1; group <= program->groups; group++) {
            free(program->names[group]);
        }
    }
    free(program->names);
    free(program->prefix);
    if (program->scratch != NULL) {
        regex_scratch_free(program->scratch);
    }
    free(program);
}

// Compiles `pattern`. Returns NULL and sets `*error` (to free) when it is not
// a valid pattern.
RegexProgram *destrier_regex_compile(const char *pattern, size_t length, char **error) {
    RegexProgram *program = calloc(1, sizeof(RegexProgram));
    if (program == NULL) {
        abort();
    }
    RegexParser parser = {
        .text = (const unsigned char *)pattern,
        .length = length,
        .program = program,
    };
    // Room for the name of group 0.
    program->names = regex_grow(NULL, &parser.names_capacity, 1, sizeof(char *));
    program->names[0] = NULL;
    RegexFlags flags = {0};
    RegexNode *root = regex_parse_alternation(&parser, &flags, 0);
    if (root != NULL && !regex_at_end(&parser)) {
        regex_fail_at(&parser, parser.at, "a `)` without its `(`");
    }
    RegexCompiler compiler = {.program = program};
    if (parser.error == NULL) {
        int save = regex_emit(&compiler, REGEX_SAVE);
        program->code[save].x = 0;
        regex_compile_node(&compiler, root);
        save = regex_emit(&compiler, REGEX_SAVE);
        program->code[save].x = 1;
        regex_emit(&compiler, REGEX_MATCH);
        // Each lookaround: its pattern alone, ending in a match, without
        // captures; a lookahead's written backward, since it runs from the
        // end of the text.
        if (parser.look_count > 0) {
            program->looks = calloc((size_t)parser.look_count, sizeof(RegexLook));
            if (program->looks == NULL) {
                abort();
            }
        }
        for (int index = 0; index < parser.look_count && !compiler.too_large; index++) {
            const RegexNode *look = parser.looks[index];
            RegexProgram *own = calloc(1, sizeof(RegexProgram));
            if (own == NULL) {
                abort();
            }
            own->borrowed_classes = true;
            RegexCompiler inner = {
                .program = own,
                .no_saves = true,
                .reversed = !look->behind,
            };
            regex_compile_node(&inner, look->children[0]);
            regex_emit(&inner, REGEX_MATCH);
            program->looks[index] =
                (RegexLook){.program = own, .behind = look->behind, .negated = look->negated};
            program->look_count = index + 1;
            compiler.too_large = compiler.too_large || inner.too_large ||
                                 program->length + own->length > REGEX_MAX_INSTRUCTIONS;
        }
        if (compiler.too_large) {
            regex_fail_at(&parser, 0,
                          "the pattern is too large once its repetitions are written out");
        }
    }
    for (int index = 0; index < parser.node_count; index++) {
        free(parser.nodes[index]->children);
        free(parser.nodes[index]);
    }
    free(parser.nodes);
    free(parser.looks);
    if (parser.error != NULL) {
        destrier_regex_free(program);
        *error = parser.error;
        return NULL;
    }
    *error = NULL;
    regex_analyze(program);
    for (int index = 0; index < program->look_count; index++) {
        RegexProgram *own = program->looks[index].program;
        own->classes = program->classes;
        own->class_count = program->class_count;
    }
    return program;
}

int destrier_regex_groups(const RegexProgram *program) {
    return program->groups;
}

// The name of group `group` (from 1), or NULL.
const char *destrier_regex_name(const RegexProgram *program, int group) {
    return group >= 1 && group <= program->groups ? program->names[group] : NULL;
}

// ----- Matching ----------------------------------------------------------------

typedef struct RegexThreads {
    int *pcs;
    int64_t *slots;  // `slot_count` per thread
    int count;
} RegexThreads;

// A job of the backtracking search: try instruction `pc` at `at`, or, when
// `slot` >= 0, give that slot back its `value`.
typedef struct RegexJob {
    int pc;
    int slot;
    int64_t value;
} RegexJob;

typedef struct RegexStackEntry {
    int pc;
    int slot;
    int64_t value;
} RegexStackEntry;

// The memory of a search, kept with its program (see `RegexProgram`).
struct RegexScratch {
    // Which instructions were added at the current position: those marked
    // with `generation`.
    unsigned *marks;
    unsigned generation;
    // The stack of `regex_add`: an instruction to explore (`slot` < 0), or a
    // slot to give back its value.
    RegexStackEntry *stack;
    int64_t *work;
    RegexThreads lists[2];
    // For the backtracking search: which (instruction, position) pairs were
    // tried, and the jobs left.
    uint64_t *visited;
    size_t visited_words;
    struct RegexJob *jobs;
    size_t jobs_capacity;
    // Where each lookaround holds, a bit per byte position of the text they
    // were worked out for (`looks_ready`, until `regex_looks_forget`).
    uint64_t **look_bits;
    size_t look_words;
    bool looks_ready;
};

static void regex_scratch_free(RegexScratch *scratch) {
    if (scratch->look_bits != NULL) {
        for (size_t index = 0; index < REGEX_MAX_LOOKS; index++) {
            free(scratch->look_bits[index]);
        }
        free(scratch->look_bits);
    }
    free(scratch->visited);
    free(scratch->jobs);
    free(scratch->marks);
    free(scratch->stack);
    free(scratch->work);
    for (int index = 0; index < 2; index++) {
        free(scratch->lists[index].pcs);
        free(scratch->lists[index].slots);
    }
    free(scratch);
}

static RegexScratch *regex_scratch(RegexProgram *program) {
    if (program->scratch != NULL) {
        return program->scratch;
    }
    size_t size = (size_t)program->length;
    size_t slot_count = (size_t)(program->groups + 1) * 2;
    RegexScratch *scratch = calloc(1, sizeof(RegexScratch));
    if (scratch == NULL) {
        abort();
    }
    scratch->marks = calloc(size, sizeof(unsigned));
    scratch->stack = malloc((2 * size + 2) * sizeof(RegexStackEntry));
    scratch->work = malloc(slot_count * sizeof(int64_t));
    for (int index = 0; index < 2; index++) {
        scratch->lists[index].pcs = malloc(size * sizeof(int));
        scratch->lists[index].slots = malloc(size * slot_count * sizeof(int64_t));
    }
    if (scratch->marks == NULL || scratch->stack == NULL || scratch->work == NULL ||
        scratch->lists[0].pcs == NULL || scratch->lists[0].slots == NULL ||
        scratch->lists[1].pcs == NULL || scratch->lists[1].slots == NULL) {
        abort();
    }
    program->scratch = scratch;
    return scratch;
}

typedef struct RegexMachine {
    const RegexProgram *program;
    const unsigned char *text;
    size_t length;
    int slot_count;
    unsigned *marks;
    unsigned generation;
    RegexStackEntry *stack;
    int64_t *work;
    // Where the pattern's lookarounds hold (see `RegexScratch`).
    uint64_t *const *looks;
} RegexMachine;

static bool regex_word_at(const RegexMachine *machine, size_t at, bool before) {
    if (before) {
        return at > 0 && regex_is_word(regex_previous(machine->text, at));
    }
    if (at >= machine->length) {
        return false;
    }
    size_t length;
    return regex_is_word(regex_decode(machine->text + at, machine->length - at, &length));
}

static bool regex_holds(const RegexMachine *machine, uint32_t kind, size_t at) {
    switch (kind) {
    case REGEX_TEXT_START:
        return at == 0;
    case REGEX_TEXT_END:
        return at == machine->length;
    case REGEX_LINE_START:
        return at == 0 || machine->text[at - 1] == '\n';
    case REGEX_LINE_END:
        return at == machine->length || machine->text[at] == '\n';
    case REGEX_WORD_BOUNDARY:
        return regex_word_at(machine, at, true) != regex_word_at(machine, at, false);
    case REGEX_NOT_WORD_BOUNDARY:
        return regex_word_at(machine, at, true) == regex_word_at(machine, at, false);
    default:
        if (kind >= REGEX_LOOK && machine->looks != NULL) {
            const uint64_t *bits = machine->looks[kind - REGEX_LOOK];
            return bits != NULL && (bits[at >> 6] >> (at & 63) & 1);
        }
        return false;
    }
}

static inline bool regex_step_matches(const RegexInstruction *instruction,
                                      const RegexProgram *program, uint32_t code);

// Follows `pc` at `at` through jumps, splits, saves and assertions, adding
// the instructions it reaches that take a character or match to `set`
// (marked with `generation`): the closure of a lookaround's pass.
static void regex_look_add(const RegexMachine *machine, const RegexProgram *own, int pc,
                           size_t at, int *set, int *count, unsigned *marks,
                           unsigned generation, int *stack) {
    int top = 0;
    stack[top++] = pc;
    while (top > 0) {
        pc = stack[--top];
        if (marks[pc] == generation) {
            continue;
        }
        marks[pc] = generation;
        const RegexInstruction *instruction = &own->code[pc];
        switch (instruction->op) {
        case REGEX_JUMP:
            stack[top++] = instruction->x;
            break;
        case REGEX_SPLIT:
            stack[top++] = instruction->y;
            stack[top++] = instruction->x;
            break;
        case REGEX_SAVE:
            stack[top++] = pc + 1;
            break;
        case REGEX_ASSERT:
            if (regex_holds(machine, instruction->code, at)) {
                stack[top++] = pc + 1;
            }
            break;
        default:
            set[(*count)++] = pc;
            break;
        }
    }
}

// Works out where lookaround `index` holds, for every byte position of the
// text that starts a character (and its end): a lookbehind's pattern runs
// forward from every position at once, marking where it can end; a
// lookahead's, written backward, runs backward the same way, marking where
// it can start. Each pass is a Pike machine without captures: linear.
static void regex_look_work_out(const RegexMachine *machine, const RegexLook *look,
                                uint64_t *bits) {
    const RegexProgram *own = look->program;
    size_t length = machine->length;
    const unsigned char *text = machine->text;
    size_t size = (size_t)own->length;
    int *lists = malloc(2 * size * sizeof(int));
    int *stack = malloc((2 * size + 2) * sizeof(int));
    unsigned *marks = calloc(size, sizeof(unsigned));
    if (lists == NULL || stack == NULL || marks == NULL) {
        abort();
    }
    int *current = lists;
    int *next = lists + size;
    int current_count = 0;
    unsigned generation = 1;
    memset(bits, 0, ((length + 1 + 63) / 64) * sizeof(uint64_t));
    size_t at = look->behind ? 0 : length;
    while (true) {
        // Threads that reached `at` from the step before keep their marks:
        // the start is added in the same generation.
        regex_look_add(machine, own, 0, at, current, &current_count, marks, generation, stack);
        bool matched = false;
        for (int index = 0; index < current_count && !matched; index++) {
            matched = own->code[current[index]].op == REGEX_MATCH;
        }
        if (matched != look->negated) {
            bits[at >> 6] |= (uint64_t)1 << (at & 63);
        }
        if (look->behind ? at >= length : at == 0) {
            break;
        }
        // The character after `at` (forward) or before it (backward).
        size_t width = 1;
        uint32_t code;
        size_t from;
        if (look->behind) {
            from = at;
            code = text[at] < 0x80 ? text[at] : regex_decode(text + at, length - at, &width);
        } else {
            from = at - 1;
            while (from > 0 && (text[from] & 0xC0) == 0x80) {
                from--;
            }
            code = regex_decode(text + from, length - from, &width);
            width = at - from;
        }
        size_t then = look->behind ? at + width : from;
        generation++;
        if (generation == 0) {
            memset(marks, 0, size * sizeof(unsigned));
            generation = 1;
        }
        int next_count = 0;
        for (int index = 0; index < current_count; index++) {
            const RegexInstruction *instruction = &own->code[current[index]];
            if (instruction->op != REGEX_MATCH && regex_step_matches(instruction, own, code)) {
                regex_look_add(machine, own, current[index] + 1, then, next, &next_count, marks,
                               generation, stack);
            }
        }
        int *swap = current;
        current = next;
        next = swap;
        current_count = next_count;
        at = then;
    }
    free(lists);
    free(stack);
    free(marks);
}

// Works out every lookaround of `program` for the text, once per text (see
// `regex_looks_forget`); gives the machine's view of them.
static uint64_t *const *regex_looks(RegexProgram *program, RegexScratch *scratch,
                                    const unsigned char *text, size_t length) {
    if (program->look_count == 0) {
        return NULL;
    }
    if (scratch->looks_ready) {
        return scratch->look_bits;
    }
    size_t words = (length + 1 + 63) / 64;
    if (scratch->look_bits == NULL) {
        scratch->look_bits = calloc(REGEX_MAX_LOOKS, sizeof(uint64_t *));
        if (scratch->look_bits == NULL) {
            abort();
        }
    }
    if (words > scratch->look_words) {
        for (int index = 0; index < program->look_count; index++) {
            free(scratch->look_bits[index]);
            scratch->look_bits[index] = NULL;
        }
        scratch->look_words = words;
    }
    for (int index = 0; index < program->look_count; index++) {
        if (scratch->look_bits[index] == NULL) {
            scratch->look_bits[index] = malloc(scratch->look_words * sizeof(uint64_t));
            if (scratch->look_bits[index] == NULL) {
                abort();
            }
        }
    }
    // Inner lookarounds come first in the list, so they are known by the
    // time an outer one's pass reads them.
    RegexMachine machine = {
        .program = program,
        .text = text,
        .length = length,
        .looks = scratch->look_bits,
    };
    for (int index = 0; index < program->look_count; index++) {
        // A lookaround not yet worked out holds nowhere meanwhile.
        memset(scratch->look_bits[index], 0, words * sizeof(uint64_t));
    }
    for (int index = 0; index < program->look_count; index++) {
        regex_look_work_out(&machine, &program->looks[index], scratch->look_bits[index]);
    }
    scratch->looks_ready = true;
    return scratch->look_bits;
}

// Before searching another text with `program`: its lookarounds must be
// worked out again.
void destrier_regex_looks_forget(RegexProgram *program) {
    if (program->scratch != NULL) {
        program->scratch->looks_ready = false;
    }
}

static inline void regex_copy_slots(int64_t *to, const int64_t *from, int count) {
    for (int slot = 0; slot < count; slot++) {
        to[slot] = from[slot];
    }
}

// Adds the threads that `pc` leads to at position `at`, with the slots in
// `machine->work`, following jumps, splits, saves and assertions.
static void regex_add(RegexMachine *machine, RegexThreads *threads, int start_pc, size_t at) {
    const RegexInstruction *code = machine->program->code;
    unsigned *marks = machine->marks;
    unsigned generation = machine->generation;
    int64_t *work = machine->work;
    int slot_count = machine->slot_count;
    RegexStackEntry *stack = machine->stack;
    int top = 0;
    int pc = start_pc;
    while (true) {
        // Follow `pc` until it ends in a thread or a dead end.
        while (marks[pc] != generation) {
            marks[pc] = generation;
            const RegexInstruction *instruction = &code[pc];
            uint8_t op = instruction->op;
            if (op == REGEX_JUMP) {
                pc = instruction->x;
            } else if (op == REGEX_SPLIT) {
                stack[top].pc = instruction->y;
                stack[top].slot = -1;
                top++;
                pc = instruction->x;
            } else if (op == REGEX_SAVE) {
                if (instruction->x < slot_count) {
                    stack[top].slot = instruction->x;
                    stack[top].value = work[instruction->x];
                    top++;
                    work[instruction->x] = (int64_t)at;
                }
                pc++;
            } else if (op == REGEX_ASSERT) {
                if (!regex_holds(machine, instruction->code, at)) {
                    break;
                }
                pc++;
            } else {
                int index = threads->count++;
                threads->pcs[index] = pc;
                regex_copy_slots(threads->slots + (size_t)index * (size_t)slot_count, work,
                                 slot_count);
                break;
            }
        }
        // Then the next branch, giving back the slots saved on the way.
        while (true) {
            if (top == 0) {
                return;
            }
            top--;
            if (stack[top].slot < 0) {
                pc = stack[top].pc;
                break;
            }
            work[stack[top].slot] = stack[top].value;
        }
    }
}

static inline bool regex_step_matches(const RegexInstruction *instruction,
                                      const RegexProgram *program, uint32_t code) {
    switch (instruction->op) {
    case REGEX_CHAR:
        return instruction->fold ? regex_case(code, false) == instruction->code
                                 : code == instruction->code;
    case REGEX_ANY:
        return true;
    case REGEX_ANY_BUT_LINE:
        return code != '\n';
    case REGEX_CLASS: {
        const RegexClass *class = &program->classes[instruction->code];
        if (code < 128) {
            return class->ascii[code >> 6] >> (code & 63) & 1;
        }
        return regex_class_has(class, code);
    }
    default:
        return false;
    }
}

// The first position from `at` where a match could start, or `length` + 1
// when there is none.
static size_t regex_skip(const RegexProgram *program, const unsigned char *text, size_t length,
                         size_t at) {
    if (program->prefix_length > 0) {
        if (at > length || length - at < program->prefix_length) {
            return length + 1;
        }
        // `memchr` for its first byte, then the rest (`memmem` is not in
        // every C library).
        const unsigned char *prefix = program->prefix;
        size_t count = program->prefix_length;
        size_t last = length - count;
        while (at <= last) {
            const unsigned char *found = memchr(text + at, prefix[0], last - at + 1);
            if (found == NULL) {
                break;
            }
            at = (size_t)(found - text);
            if (memcmp(found + 1, prefix + 1, count - 1) == 0) {
                return at;
            }
            at++;
        }
        return length + 1;
    }
    while (at < length && !program->starts[text[at]]) {
        at++;
    }
    return at < length ? at : length + 1;
}

// The most (instruction, position) pairs the backtracking search tracks:
// past that, the text is long enough for the Pike machine to be as fast.
#define REGEX_BACKTRACK_BITS (256 * 1024)

static inline void regex_push_job(RegexScratch *scratch, size_t *top, int pc, int slot,
                                  int64_t value) {
    if (*top == scratch->jobs_capacity) {
        scratch->jobs_capacity = scratch->jobs_capacity == 0 ? 64 : scratch->jobs_capacity * 2;
        scratch->jobs = realloc(scratch->jobs, scratch->jobs_capacity * sizeof(RegexJob));
        if (scratch->jobs == NULL) {
            abort();
        }
    }
    scratch->jobs[*top].pc = pc;
    scratch->jobs[*top].slot = slot;
    scratch->jobs[*top].value = value;
    (*top)++;
}

// The search of `destrier_regex_execute` for short texts, as RE2's "bit
// state": a depth-first search that tries the branches in the order the
// Pike machine ranks them, so it finds the same match, and never tries an
// instruction at a position twice, so it stays linear. Without threads to
// copy, it is several times faster on short texts. Positions are kept in
// the jobs as `pc` + the position times the program's length.
static bool regex_backtrack(RegexProgram *program, RegexScratch *scratch, const char *text,
                            size_t length, size_t start, bool anchored, bool whole,
                            bool starts_text, bool can_skip, int64_t *slots) {
    int slot_count = slots == NULL ? 0 : (program->groups + 1) * 2;
    size_t size = (size_t)program->length;
    size_t span = length - start + 1;
    size_t words = (span * size + 63) / 64;
    if (words > scratch->visited_words) {
        free(scratch->visited);
        scratch->visited = malloc(words * sizeof(uint64_t));
        if (scratch->visited == NULL) {
            abort();
        }
        scratch->visited_words = words;
    }
    uint64_t *visited = scratch->visited;
    memset(visited, 0, words * sizeof(uint64_t));
    const unsigned char *bytes = (const unsigned char *)text;
    const RegexInstruction *code = program->code;
    int64_t *work = scratch->work;
    RegexMachine machine = {
        .program = program,
        .text = bytes,
        .length = length,
        .looks = regex_looks(program, scratch, bytes, length),
    };
    size_t from = start;
    while (true) {
        if (can_skip) {
            from = regex_skip(program, bytes, length, from);
            if (from > length) {
                return false;
            }
        }
        for (int slot = 0; slot < slot_count; slot++) {
            work[slot] = -1;
        }
        size_t top = 0;
        int pc = 0;
        size_t at = from;
        while (true) {
            // Follow `pc` at `at` until it fails or matches.
            while (true) {
                size_t bit = (size_t)pc * span + (at - start);
                uint64_t mask = (uint64_t)1 << (bit & 63);
                if (visited[bit >> 6] & mask) {
                    break;
                }
                visited[bit >> 6] |= mask;
                const RegexInstruction *instruction = &code[pc];
                uint8_t op = instruction->op;
                if (op == REGEX_JUMP) {
                    pc = instruction->x;
                } else if (op == REGEX_SPLIT) {
                    regex_push_job(scratch, &top, instruction->y, -1, (int64_t)at);
                    pc = instruction->x;
                } else if (op == REGEX_SAVE) {
                    if (instruction->x < slot_count) {
                        regex_push_job(scratch, &top, 0, instruction->x, work[instruction->x]);
                        work[instruction->x] = (int64_t)at;
                    }
                    pc++;
                } else if (op == REGEX_ASSERT) {
                    if (!regex_holds(&machine, instruction->code, at)) {
                        break;
                    }
                    pc++;
                } else if (op == REGEX_MATCH) {
                    if (whole && at != length) {
                        break;
                    }
                    regex_copy_slots(slots == NULL ? work : slots, work, slot_count);
                    return true;
                } else {
                    if (at >= length) {
                        break;
                    }
                    uint32_t character = bytes[at];
                    size_t width = 1;
                    if (character >= 0x80) {
                        character = regex_decode(bytes + at, length - at, &width);
                    }
                    if (!regex_step_matches(instruction, program, character)) {
                        break;
                    }
                    pc++;
                    at += width;
                }
            }
            // Then the next branch, giving back the slots saved on the way.
            bool more = false;
            while (top > 0) {
                RegexJob *job = &scratch->jobs[--top];
                if (job->slot >= 0) {
                    work[job->slot] = job->value;
                    continue;
                }
                pc = job->pc;
                at = (size_t)job->value;
                more = true;
                break;
            }
            if (!more) {
                break;
            }
        }
        if (anchored || starts_text || from >= length) {
            return false;
        }
        size_t width = 1;
        if (bytes[from] >= 0x80) {
            regex_decode(bytes + from, length - from, &width);
        }
        from += width;
    }
}

// Searches `text` from byte `start` for the leftmost match (the one Perl
// would find). `anchored` makes it start at `start`; `whole` makes it end at
// the end of the text. Fills `slots` (2 per group, group 0 the whole match,
// byte offsets or -1) and returns whether there was a match. With `slots`
// NULL, only says whether there is a match, which is faster.
bool destrier_regex_execute(RegexProgram *program, const char *text, size_t length,
                            size_t start, bool anchored, bool whole, int64_t *slots) {
    int slot_count = slots == NULL ? 0 : (program->groups + 1) * 2;
    RegexScratch *scratch = regex_scratch(program);
    RegexMachine machine = {
        .program = program,
        .text = (const unsigned char *)text,
        .length = length,
        .slot_count = slot_count,
        .marks = scratch->marks,
        .generation = scratch->generation,
        .stack = scratch->stack,
        .work = scratch->work,
        .looks = regex_looks(program, scratch, (const unsigned char *)text, length),
    };
    RegexThreads *current = &scratch->lists[0];
    RegexThreads *next = &scratch->lists[1];
    current->count = 0;
    next->count = 0;
    bool matched = false;
    // A pattern starting with `\A` can only match at the text's start.
    bool starts_text = program->length > 1 && program->code[1].op == REGEX_ASSERT &&
                       program->code[1].code == REGEX_TEXT_START;
    bool can_skip = !anchored && !starts_text &&
                    (program->prefix_length > 0 || program->starts_known);
    if (start <= length && (length - start + 1) * (size_t)program->length <= REGEX_BACKTRACK_BITS) {
        return regex_backtrack(program, scratch, text, length, start, anchored, whole,
                               starts_text, can_skip, slots);
    }
    size_t at = start;
    // A new generation for the threads added at `at` (marks left by an
    // earlier search are for other positions).
    bool fresh = true;
    while (true) {
        if (current->count == 0 && can_skip && !matched) {
            // No thread alive: go straight to where a match can start.
            size_t skipped = regex_skip(program, machine.text, length, at);
            if (skipped > length) {
                break;
            }
            fresh = fresh || skipped != at;
            at = skipped;
        }
        if (fresh) {
            machine.generation++;
            if (machine.generation == 0) {
                memset(machine.marks, 0, (size_t)program->length * sizeof(unsigned));
                machine.generation = 1;
            }
            fresh = false;
        }
        if (!matched && (at == start || (!anchored && !starts_text))) {
            // Threads already added at `at` (by the step before) come first;
            // the marks keep this one from adding them again.
            for (int slot = 0; slot < slot_count; slot++) {
                machine.work[slot] = -1;
            }
            regex_add(&machine, current, 0, at);
        }
        if (current->count == 0) {
            if (matched || anchored || starts_text || at >= length) {
                break;
            }
        }
        uint32_t code = 0;
        size_t width = 0;
        if (at < length) {
            unsigned char first = machine.text[at];
            if (first < 0x80) {
                code = first;
                width = 1;
            } else {
                code = regex_decode(machine.text + at, length - at, &width);
            }
        }
        machine.generation++;
        if (machine.generation == 0) {
            memset(machine.marks, 0, (size_t)program->length * sizeof(unsigned));
            machine.generation = 1;
        }
        next->count = 0;
        for (int index = 0; index < current->count; index++) {
            int pc = current->pcs[index];
            int64_t *thread_slots = current->slots + (size_t)index * (size_t)slot_count;
            const RegexInstruction *instruction = &program->code[pc];
            if (instruction->op == REGEX_MATCH) {
                if (whole && at != length) {
                    continue;
                }
                if (slots == NULL) {
                    // Any match will do.
                    scratch->generation = machine.generation;
                    return true;
                }
                regex_copy_slots(slots, thread_slots, slot_count);
                matched = true;
                // Threads after this one are worse matches.
                break;
            }
            if (at < length && regex_step_matches(instruction, program, code)) {
                regex_copy_slots(machine.work, thread_slots, slot_count);
                regex_add(&machine, next, pc + 1, at + width);
            }
        }
        RegexThreads *swap = current;
        current = next;
        next = swap;
        if (at >= length) {
            break;
        }
        at += width;
    }
    scratch->generation = machine.generation;
    return matched;
}

#ifndef DESTRIER_REGEX_ENGINE_ONLY

// ----- Runtime glue ------------------------------------------------------------

// Each thread keeps the programs of the patterns it used last, so that a
// pattern written once in a loop is compiled once.
#define REGEX_CACHE_SIZE 32

typedef struct RegexCached {
    char *pattern;
    size_t length;
    uint64_t hash;
    RegexProgram *program;
    char *error;
} RegexCached;

static _Thread_local RegexCached regex_cache[REGEX_CACHE_SIZE];
static _Thread_local unsigned regex_cache_next;

static uint64_t regex_hash(const char *bytes, size_t length) {
    uint64_t hash = 1469598103934665603ULL;
    for (size_t index = 0; index < length; index++) {
        hash = (hash ^ (unsigned char)bytes[index]) * 1099511628211ULL;
    }
    return hash;
}

static _Thread_local RegexCached *regex_cache_last;
static RegexCached *regex_cached_find(String *pattern, size_t length);

static RegexCached *regex_cached(String *pattern) {
    size_t length = (size_t)pattern->length;
    // Most calls use the pattern of the call before: no need to hash it.
    RegexCached *last = regex_cache_last;
    if (last != NULL && last->pattern != NULL && last->length == length &&
        memcmp(last->pattern, pattern->bytes, length) == 0) {
        return last;
    }
    RegexCached *entry = regex_cached_find(pattern, length);
    regex_cache_last = entry;
    return entry;
}

static RegexCached *regex_cached_find(String *pattern, size_t length) {
    uint64_t hash = regex_hash(pattern->bytes, length);
    for (int index = 0; index < REGEX_CACHE_SIZE; index++) {
        RegexCached *entry = &regex_cache[index];
        if (entry->pattern != NULL && entry->hash == hash && entry->length == length &&
            memcmp(entry->pattern, pattern->bytes, length) == 0) {
            return entry;
        }
    }
    RegexCached *entry = &regex_cache[regex_cache_next++ % REGEX_CACHE_SIZE];
    free(entry->pattern);
    free(entry->error);
    destrier_regex_free(entry->program);
    entry->pattern = malloc(length + 1);
    if (entry->pattern == NULL) {
        abort();
    }
    memcpy(entry->pattern, pattern->bytes, length);
    entry->length = length;
    entry->hash = hash;
    entry->program = destrier_regex_compile(pattern->bytes, length, &entry->error);
    return entry;
}

static RegexProgram *regex_program(String *pattern) {
    RegexCached *entry = regex_cached(pattern);
    if (entry->program == NULL) {
        size_t size = strlen(entry->error) + 64;
        char *message = allocate_bytes(size);
        snprintf(message, size, "regex: not a valid pattern: %s", entry->error);
        raise_panic(message);
    }
    return entry->program;
}

// Why `pattern` is not a valid pattern, or "" when it is one.
String *destrier_regex_error(String *pattern) {
    RegexCached *entry = regex_cached(pattern);
    return string_from_c(entry->error == NULL ? "" : entry->error);
}

// The names of the pattern's groups, one per group in order ("" for a group
// without a name).
List *destrier_regex_names(String *pattern, const TypeInfo *info) {
    RegexProgram *program = regex_program(pattern);
    List *list = destrier_list_new(info, program->groups);
    String **names = (String **)list->data;
    for (int group = 1; group <= program->groups; group++) {
        const char *name = destrier_regex_name(program, group);
        names[group - 1] = string_from_c(name == NULL ? "" : name);
    }
    return list;
}

// Converts byte offsets into `text`, all of them in `positions` (-1 for
// none), into character offsets, in place.
static void regex_to_characters(String *text, int64_t *positions, size_t count) {
    bool ascii = true;
    for (int64_t index = 0; index < text->length && ascii; index++) {
        ascii = (unsigned char)text->bytes[index] < 0x80;
    }
    if (ascii) {
        return;
    }
    // The character offset of each byte offset, up to the end.
    int64_t *characters = malloc((size_t)(text->length + 1) * sizeof(int64_t));
    if (characters == NULL) {
        abort();
    }
    // `characters[i]`: the number of characters before byte `i`.
    int64_t count_so_far = 0;
    for (int64_t index = 0; index <= text->length; index++) {
        if (index < text->length && ((unsigned char)text->bytes[index] & 0xC0) != 0x80) {
            characters[index] = count_so_far++;
        } else {
            characters[index] = count_so_far;
        }
    }
    for (size_t index = 0; index < count; index++) {
        if (positions[index] >= 0) {
            positions[index] = characters[positions[index]];
        }
    }
    free(characters);
}

// The byte offset of character `start` of `text`, clamped to its end.
static size_t regex_byte_of(String *text, int64_t start) {
    if (start <= 0) {
        return 0;
    }
    int64_t seen = 0;
    for (int64_t index = 0; index < text->length; index++) {
        if (((unsigned char)text->bytes[index] & 0xC0) != 0x80) {
            if (seen == start) {
                return (size_t)index;
            }
            seen++;
        }
    }
    return (size_t)text->length;
}

// Matches `pattern` in `text` from character `start`. `mode` 0 finds the
// first match, 1 every match that does not overlap the one before, 2 a
// match of the whole text. The list holds, per match, the start and end of
// the match then of each group, in characters (-1 for a group that took no
// part). Modes 3 (somewhere in the text) and 4 (the whole text) only say
// whether there is a match: the list is [0] when there is one, else empty.
List *destrier_regex_run(String *pattern, String *text, int64_t start_word, int64_t mode_word,
                         const TypeInfo *info) {
    RegexProgram *program = regex_program(pattern);
    destrier_regex_looks_forget(program);
    int64_t start = is_small(start_word) ? small_value(start_word) : INT64_MAX;
    int64_t mode = is_small(mode_word) ? small_value(mode_word) : 0;
    if (mode == 3 || mode == 4) {
        size_t from = mode == 4 ? 0 : regex_byte_of(text, start);
        bool found = from <= (size_t)text->length &&
                     destrier_regex_execute(program, text->bytes, (size_t)text->length, from,
                                            mode == 4, mode == 4, NULL);
        List *list = destrier_list_new(info, found ? 1 : 0);
        if (found) {
            ((int64_t *)list->data)[0] = 1;  // 0, as a small Int
        }
        return list;
    }
    size_t slot_count = (size_t)(program->groups + 1) * 2;
    int64_t *found = NULL;
    size_t found_count = 0;
    size_t found_capacity = 0;
    int64_t *slots = malloc(slot_count * sizeof(int64_t));
    if (slots == NULL) {
        abort();
    }
    size_t length = (size_t)text->length;
    size_t at = regex_byte_of(text, start);
    int64_t last_end = -1;
    while (at <= length) {
        if (!destrier_regex_execute(program, text->bytes, length, at, mode == 2, mode == 2,
                                    slots)) {
            break;
        }
        if (mode == 1 && slots[0] == slots[1] && slots[1] == last_end) {
            // An empty match right after the last match: look one character
            // further.
            if (at >= length) {
                break;
            }
            size_t width;
            regex_decode((const unsigned char *)text->bytes + at, length - at, &width);
            at += width;
            continue;
        }
        if (found_count + slot_count > found_capacity) {
            found_capacity = (found_capacity + slot_count) * 2;
            found = realloc(found, found_capacity * sizeof(int64_t));
            if (found == NULL) {
                abort();
            }
        }
        memcpy(found + found_count, slots, slot_count * sizeof(int64_t));
        found_count += slot_count;
        if (mode != 1) {
            break;
        }
        last_end = slots[1];
        if (slots[1] > (int64_t)at || slots[0] != slots[1]) {
            at = (size_t)slots[1];
        } else {
            if (at >= length) {
                break;
            }
            size_t width;
            regex_decode((const unsigned char *)text->bytes + at, length - at, &width);
            at += width;
        }
    }
    free(slots);
    regex_to_characters(text, found, found_count);
    List *list = destrier_list_new(info, (int64_t)found_count);
    int64_t *words = (int64_t *)list->data;
    for (size_t index = 0; index < found_count; index++) {
        words[index] = found[index] * 2 + 1;
    }
    free(found);
    return list;
}

#endif
