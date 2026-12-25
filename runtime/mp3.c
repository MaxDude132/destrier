// MP3 files (MPEG-1, 2 and 2.5 audio, layer III) from samples, for
// `encode` in the `sound` module. Included by sound.c, whose `SoundBits` it
// writes to.
//
// Each frame holds one or two granules of 576 samples a channel. A granule
// goes through these steps:
//
// 1. 32 filters cut it into bands, 18 values each (`mp3_split`).
// 2. A cosine transform cuts each band into 18 lines, or into three times 6
//    where a sound starts suddenly (`mp3_lines`): what the rounding adds
//    is then heard after the start, which covers it, and not before.
// 3. How much noise the ear misses is worked out for each scale factor band
//    (`mp3_allowed`), from the loudness around it.
// 4. Each band gets the coarsest step that stays under it (`mp3_plan`).
// 5. The steps move up or down together until the granule fits the bits it
//    has (`mp3_fit`), and its lines are written with the Huffman tables that
//    make them shortest (`mp3_count`, `mp3_write_granule`).
//
// Every frame has the same size, give or take a byte. Bits that one leaves
// are used by the next ones (the "reservoir").

#define MP3_LINES 576
#define MP3_BANDS 39
#define MP3_LARGEST 8206  // the largest number the tables can write
#define MP3_SHORT 2       // the block type of three short transforms

// The filters' shape: the first half, times 65536; the second mirrors it.
static const int32_t mp3_window[257] = {
    0, -1, -1, -1, -1, -1, -1, -2, -2, -2, -2, -3, -3, -4, -4, -5, -5, -6, -7, -7, -8, -9, -10, -11,
    -13, -14, -16, -17, -19, -21, -24, -26, -29, -31, -35, -38, -41, -45, -49, -53, -58, -63, -68,
    -73, -79, -85, -91, -97, -104, -111, -117, -125, -132, -139, -147, -154, -161, -169, -176,
    -183, -190, -196, -202, -208, -213, -218, -222, -225, -227, -228, -228, -227, -224, -221, -215,
    -208, -200, -189, -177, -163, -146, -127, -106, -83, -57, -29, 2, 36, 72, 111, 153, 197, 244,
    294, 347, 401, 459, 519, 581, 645, 711, 779, 848, 919, 991, 1064, 1137, 1210, 1283, 1356, 1428,
    1498, 1567, 1634, 1698, 1759, 1817, 1870, 1919, 1962, 2001, 2032, 2057, 2075, 2085, 2087, 2080,
    2063, 2037, 2000, 1952, 1893, 1822, 1739, 1644, 1535, 1414, 1280, 1131, 970, 794, 605, 402,
    185, -45, -288, -545, -814, -1095, -1388, -1692, -2006, -2330, -2663, -3004, -3351, -3705,
    -4063, -4425, -4788, -5153, -5517, -5879, -6237, -6589, -6935, -7271, -7597, -7910, -8209,
    -8491, -8755, -8998, -9219, -9416, -9585, -9727, -9838, -9916, -9959, -9966, -9935, -9863,
    -9750, -9592, -9389, -9139, -8840, -8492, -8092, -7640, -7134, -6574, -5959, -5288, -4561,
    -3776, -2935, -2037, -1082, -70, 998, 2122, 3300, 4533, 5818, 7154, 8540, 9975, 11455, 12980,
    14548, 16155, 17799, 19478, 21189, 22929, 24694, 26482, 28289, 30112, 31947, 33791, 35640,
    37489, 39336, 41176, 43006, 44821, 46617, 48390, 50137, 51853, 53534, 55178, 56778, 58333,
    59838, 61289, 62684, 64019, 65290, 66494, 67629, 68692, 69679, 70590, 71420, 72169, 72835,
    73415, 73908, 74313, 74630, 74856, 74992, 75038,
};

// The Huffman tables for pairs of numbers, one after the other: each word
// is a code's length (from bit 20) and the code. Tables 16 to 23 share the
// codes of 16, and 24 to 31 those of 24: they differ in the bits they add
// for numbers from 15 on.
static const uint32_t mp3_codes[1378] = {
    0x100001, 0x300001, 0x200001, 0x300000, 0x100001, 0x300002, 0x600001, 0x300003, 0x300001,
    0x500001, 0x500003, 0x500002, 0x600000, 0x200003, 0x200002, 0x600001, 0x300001, 0x200001,
    0x500001, 0x500003, 0x500002, 0x600000, 0x100001, 0x300002, 0x600006, 0x700005, 0x300003,
    0x300001, 0x600004, 0x700004, 0x600007, 0x600005, 0x700007, 0x800001, 0x700006, 0x600001,
    0x700001, 0x800000, 0x300007, 0x300003, 0x500005, 0x700001, 0x300006, 0x200002, 0x400003,
    0x500002, 0x400005, 0x400004, 0x500004, 0x600001, 0x600003, 0x500003, 0x600002, 0x700000,
    0x100001, 0x300002, 0x60000A, 0x800013, 0x800010, 0x90000A, 0x300003, 0x400003, 0x600007,
    0x70000A, 0x700005, 0x800003, 0x60000B, 0x500004, 0x70000D, 0x800011, 0x800008, 0x900004,
    0x70000C, 0x70000B, 0x800012, 0x90000F, 0x90000B, 0x900002, 0x700007, 0x700006, 0x800009,
    0x90000E, 0x900003, 0xA00001, 0x800006, 0x800004, 0x900005, 0xA00003, 0xA00002, 0xA00000,
    0x200003, 0x300004, 0x600006, 0x800012, 0x80000C, 0x900005, 0x300005, 0x200001, 0x400002,
    0x800010, 0x800009, 0x800003, 0x600007, 0x400003, 0x600005, 0x80000E, 0x800007, 0x900003,
    0x800013, 0x800011, 0x80000F, 0x90000D, 0x90000A, 0xA00004, 0x80000D, 0x700005, 0x800008,
    0x90000B, 0xA00005, 0xA00001, 0x90000C, 0x800004, 0x900004, 0x900001, 0xB00001, 0xB00000,
    0x300007, 0x300005, 0x500009, 0x60000E, 0x80000F, 0x900007, 0x300006, 0x300004, 0x400005,
    0x500005, 0x600006, 0x800007, 0x400007, 0x400006, 0x500008, 0x600008, 0x700008, 0x800005,
    0x60000F, 0x500006, 0x600009, 0x70000A, 0x700005, 0x800001, 0x70000B, 0x600007, 0x700009,
    0x700006, 0x800004, 0x900001, 0x80000E, 0x700004, 0x800006, 0x800002, 0x900006, 0x900000,
    0x100001, 0x300002, 0x60000A, 0x800017, 0x900023, 0x90001E, 0x90000C, 0xA00011, 0x300003,
    0x400003, 0x600008, 0x70000C, 0x800012, 0x900015, 0x80000C, 0x800007, 0x60000B, 0x600009,
    0x70000F, 0x800015, 0x900020, 0xA00028, 0x900013, 0x900006, 0x70000E, 0x70000D, 0x800016,
    0x900022, 0xA0002E, 0xA00017, 0x900012, 0xA00007, 0x800014, 0x800013, 0x900021, 0xA0002F,
    0xA0001B, 0xA00016, 0xA00009, 0xA00003, 0x90001F, 0x900016, 0xA00029, 0xA0001A, 0xB00015,
    0xB00014, 0xA00005, 0xB00003, 0x80000E, 0x80000D, 0x90000A, 0xA0000B, 0xA00010, 0xA00006,
    0xB00005, 0xB00001, 0x900009, 0x800008, 0x900007, 0xA00008, 0xA00004, 0xB00004, 0xB00002,
    0xB00000, 0x200003, 0x300004, 0x50000A, 0x700018, 0x800022, 0x900021, 0x800015, 0x90000F,
    0x300005, 0x300003, 0x400004, 0x60000A, 0x800020, 0x800011, 0x70000B, 0x80000A, 0x50000B,
    0x500007, 0x60000D, 0x700012, 0x80001E, 0x90001F, 0x800014, 0x800005, 0x700019, 0x60000B,
    0x700013, 0x90003B, 0x80001B, 0xA00012, 0x80000C, 0x900005, 0x800023, 0x800021, 0x80001F,
    0x90003A, 0x90001E, 0xA00010, 0x900007, 0xA00005, 0x80001C, 0x80001A, 0x900020, 0xA00013,
    0xA00011, 0xB0000F, 0xA00008, 0xB0000E, 0x80000E, 0x70000C, 0x700009, 0x80000D, 0x90000E,
    0xA00009, 0xA00004, 0xA00001, 0x80000B, 0x700004, 0x800006, 0x900006, 0xA00006, 0xA00003,
    0xA00002, 0xA00000, 0x400009, 0x300006, 0x500010, 0x700021, 0x800029, 0x900027, 0x900026,
    0x90001A, 0x300007, 0x300005, 0x400006, 0x500009, 0x700017, 0x700010, 0x80001A, 0x80000B,
    0x500011, 0x400007, 0x50000B, 0x60000E, 0x700015, 0x80001E, 0x70000A, 0x800007, 0x600011,
    0x50000A, 0x60000F, 0x60000C, 0x700012, 0x80001C, 0x80000E, 0x800005, 0x700020, 0x60000D,
    0x700016, 0x700013, 0x800012, 0x800010, 0x800009, 0x900005, 0x800028, 0x700011, 0x80001F,
    0x80001D, 0x800011, 0x90000D, 0x800004, 0x900002, 0x80001B, 0x70000C, 0x70000B, 0x80000F,
    0x80000A, 0x900007, 0x900004, 0xA00001, 0x90001B, 0x80000C, 0x800008, 0x90000C, 0x900006,
    0x900003, 0x900001, 0xA00000, 0x100001, 0x400005, 0x60000E, 0x700015, 0x800022, 0x900033,
    0x90002E, 0xA00047, 0x90002A, 0xA00034, 0xB00044, 0xB00034, 0xC00043, 0xC0002C, 0xD0002B,
    0xD00013, 0x300003, 0x400004, 0x60000C, 0x700013, 0x80001F, 0x80001A, 0x90002C, 0x900021,
    0x90001F, 0x900018, 0xA00020, 0xA00018, 0xB0001F, 0xC00023, 0xC00016, 0xC0000E, 0x60000F,
    0x60000D, 0x700017, 0x800024, 0x90003B, 0x900031, 0xA0004D, 0xA00041, 0x90001D, 0xA00028,
    0xA0001E, 0xB00028, 0xB0001B, 0xC00021, 0xD0002A, 0xD00010, 0x700016, 0x700014, 0x800025,
    0x90003D, 0x900038, 0xA0004F, 0xA00049, 0xA00040, 0xA0002B, 0xB0004C, 0xB00038, 0xB00025,
    0xB0001A, 0xC0001F, 0xD00019, 0xD0000E, 0x800023, 0x700010, 0x90003C, 0x900039, 0xA00061,
    0xA0004B, 0xB00072, 0xB0005B, 0xA00036, 0xB00049, 0xB00037, 0xC00029, 0xC00030, 0xD00035,
    0xD00017, 0xE00018, 0x90003A, 0x80001B, 0x900032, 0xA00060, 0xA0004C, 0xA00046, 0xB0005D,
    0xB00054, 0xB0004D, 0xB0003A, 0xC0004F, 0xB0001D, 0xD0004A, 0xD00031, 0xE00029, 0xE00011,
    0x90002F, 0x90002D, 0xA0004E, 0xA0004A, 0xB00073, 0xB0005E, 0xB0005A, 0xB0004F, 0xB00045,
    0xC00053, 0xC00047, 0xC00032, 0xD0003B, 0xD00026, 0xE00024, 0xE0000F, 0xA00048, 0x900022,
    0xA00038, 0xB0005F, 0xB0005C, 0xB00055, 0xC0005B, 0xC0005A, 0xC00056, 0xC00049, 0xD0004D,
    0xD00041, 0xD00033, 0xE0002C, 0x100002B, 0x100002A, 0x90002B, 0x800014, 0x90001E, 0xA0002C,
    0xA00037, 0xB0004E, 0xB00048, 0xC00057, 0xC0004E, 0xC0003D, 0xC0002E, 0xD00036, 0xD00025,
    0xE0001E, 0xF00014, 0xF00010, 0xA00035, 0x900019, 0xA00029, 0xA00025, 0xB0002C, 0xB0003B,
    0xB00036, 0xD00051, 0xC00042, 0xD0004C, 0xD00039, 0xE00036, 0xE00025, 0xE00012, 0x1000027,
    0xF0000B, 0xA00023, 0xA00021, 0xA0001F, 0xB00039, 0xB0002A, 0xC00052, 0xC00048, 0xD00050,
    0xC0002F, 0xD0003A, 0xE00037, 0xD00015, 0xE00016, 0xF0001A, 0x1000026, 0x1100016, 0xB00035,
    0xA00019, 0xA00017, 0xB00026, 0xC00046, 0xC0003C, 0xC00033, 0xC00024, 0xD00037, 0xD0001A,
    0xD00022, 0xE00017, 0xF0001B, 0xF0000E, 0xF00009, 0x1000007, 0xB00022, 0xB00020, 0xB0001C,
    0xC00027, 0xC00031, 0xD0004B, 0xC0001E, 0xD00034, 0xE00030, 0xE00028, 0xF00034, 0xF0001C,
    0xF00012, 0x1000011, 0x1000009, 0x1000005, 0xC0002D, 0xB00015, 0xC00022, 0xD00040, 0xD00038,
    0xD00032, 0xE00031, 0xE0002D, 0xE0001F, 0xE00013, 0xE0000C, 0xF0000F, 0x100000A, 0xF00007,
    0x1000006, 0x1000003, 0xD00030, 0xC00017, 0xC00014, 0xD00027, 0xD00024, 0xD00023, 0xF00035,
    0xE00015, 0xE00010, 0x1100017, 0xF0000D, 0xF0000A, 0xF00006, 0x1100001, 0x1000004, 0x1000002,
    0xC00010, 0xC0000F, 0xD00011, 0xE0001B, 0xE00019, 0xE00014, 0xF0001D, 0xE0000B, 0xF00011,
    0xF0000C, 0x1000010, 0x1000008, 0x1300001, 0x1200001, 0x1300000, 0x1000001, 0x300007, 0x40000C,
    0x500012, 0x700035, 0x70002F, 0x80004C, 0x90007C, 0x90006C, 0x900059, 0xA0007B, 0xA0006C,
    0xB00077, 0xB0006B, 0xB00051, 0xC0007A, 0xD0003F, 0x40000D, 0x300005, 0x500010, 0x60001B,
    0x70002E, 0x700024, 0x80003D, 0x800033, 0x80002A, 0x900046, 0x900034, 0xA00053, 0xA00041,
    0xA00029, 0xB0003B, 0xB00024, 0x500013, 0x500011, 0x50000F, 0x600018, 0x700029, 0x700022,
    0x80003B, 0x800030, 0x800028, 0x900040, 0x900032, 0xA0004E, 0xA0003E, 0xB00050, 0xB00038,
    0xB00021, 0x60001D, 0x60001C, 0x600019, 0x70002B, 0x700027, 0x80003F, 0x800037, 0x90005D,
    0x90004C, 0x90003B, 0xA0005D, 0xA00048, 0xA00036, 0xB0004B, 0xB00032, 0xB0001D, 0x700034,
    0x600016, 0x70002A, 0x700028, 0x800043, 0x800039, 0x90005F, 0x90004F, 0x900048, 0x900039,
    0xA00059, 0xA00045, 0xA00031, 0xB00042, 0xB0002E, 0xB0001B, 0x80004D, 0x700025, 0x700023,
    0x800042, 0x80003A, 0x800034, 0x90005B, 0x90004A, 0x90003E, 0x900030, 0xA0004F, 0xA0003F,
    0xB0005A, 0xB0003E, 0xB00028, 0xC00026, 0x90007D, 0x700020, 0x80003C, 0x800038, 0x800032,
    0x90005C, 0x90004E, 0x900041, 0x900037, 0xA00057, 0xA00047, 0xA00033, 0xB00049, 0xB00033,
    0xC00046, 0xC0001E, 0x90006D, 0x800035, 0x800031, 0x90005E, 0x900058, 0x90004B, 0x900042,
    0xA0007A, 0xA0005B, 0xA00049, 0xA00038, 0xA0002A, 0xB00040, 0xB0002C, 0xB00015, 0xC00019,
    0x90005A, 0x80002B, 0x800029, 0x90004D, 0x900049, 0x90003F, 0x900038, 0xA0005C, 0xA0004D,
    0xA00042, 0xA0002F, 0xB00043, 0xB00030, 0xC00035, 0xC00024, 0xC00014, 0x900047, 0x800022,
    0x900043, 0x90003C, 0x90003A, 0x900031, 0xA00058, 0xA0004C, 0xA00043, 0xB0006A, 0xB00047,
    0xB00036, 0xB00026, 0xC00027, 0xC00017, 0xC0000F, 0xA0006D, 0x900035, 0x900033, 0x90002F,
    0xA0005A, 0xA00052, 0xA0003A, 0xA00039, 0xA00030, 0xB00048, 0xB00039, 0xB00029, 0xB00017,
    0xC0001B, 0xD0003E, 0xC00009, 0xA00056, 0x90002A, 0x900028, 0x900025, 0xA00046, 0xA00040,
    0xA00034, 0xA0002B, 0xB00046, 0xB00037, 0xB0002A, 0xB00019, 0xC0001D, 0xC00012, 0xC0000B,
    0xD0000B, 0xB00076, 0xA00044, 0x90001E, 0xA00037, 0xA00032, 0xA0002E, 0xB0004A, 0xB00041,
    0xB00031, 0xB00027, 0xB00018, 0xB00010, 0xC00016, 0xC0000D, 0xD0000E, 0xD00007, 0xB0005B,
    0xA0002C, 0xA00027, 0xA00026, 0xA00022, 0xB0003F, 0xB00034, 0xB0002D, 0xB0001F, 0xC00034,
    0xC0001C, 0xC00013, 0xC0000E, 0xC00008, 0xD00009, 0xD00003, 0xC0007B, 0xB0003C, 0xB0003A,
    0xB00035, 0xB0002F, 0xB0002B, 0xB00020, 0xB00016, 0xC00025, 0xC00018, 0xC00011, 0xC0000C,
    0xD0000F, 0xD0000A, 0xC00002, 0xD00001, 0xC00047, 0xB00025, 0xB00022, 0xB0001E, 0xB0001C,
    0xB00014, 0xB00011, 0xC0001A, 0xC00015, 0xC00010, 0xC0000A, 0xC00006, 0xD00008, 0xD00006,
    0xD00002, 0xD00000, 0x100001, 0x400005, 0x60000E, 0x80002C, 0x90004A, 0x90003F, 0xA0006E,
    0xA0005D, 0xB000AC, 0xB00095, 0xB0008A, 0xC000F2, 0xC000E1, 0xC000C3, 0xD00178, 0x900011,
    0x300003, 0x400004, 0x60000C, 0x700014, 0x800023, 0x90003E, 0x900035, 0x90002F, 0xA00053,
    0xA0004B, 0xA00044, 0xB00077, 0xC000C9, 0xB0006B, 0xC000CF, 0x800009, 0x60000F, 0x60000D,
    0x700017, 0x800026, 0x900043, 0x90003A, 0xA00067, 0xA0005A, 0xB000A1, 0xA00048, 0xB0007F,
    0xB00075, 0xB0006E, 0xC000D1, 0xC000CE, 0x900010, 0x80002D, 0x700015, 0x800027, 0x900045,
    0x900040, 0xA00072, 0xA00063, 0xA00057, 0xB0009E, 0xB0008C, 0xC000FC, 0xC000D4, 0xC000C7,
    0xD00183, 0xD0016D, 0xA0001A, 0x90004B, 0x800024, 0x900044, 0x900041, 0xA00073, 0xA00065,
    0xB000B3, 0xB000A4, 0xB0009B, 0xC00108, 0xC000F6, 0xC000E2, 0xD0018B, 0xD0017E, 0xD0016A,
    0x900009, 0x900042, 0x80001E, 0x90003B, 0x900038, 0xA00066, 0xB000B9, 0xB000AD, 0xC00109,
    0xB0008E, 0xC000FD, 0xC000E8, 0xD00190, 0xD00184, 0xD0017A, 0xE001BD, 0xA00010, 0xA0006F,
    0x900036, 0x900034, 0xA00064, 0xB000B8, 0xB000B2, 0xB000A0, 0xB00085, 0xC00101, 0xC000F4,
    0xC000E4, 0xC000D9, 0xD00181, 0xD0016E, 0xE002CB, 0xA0000A, 0xA00062, 0x900030, 0xA0005B,
    0xA00058, 0xB000A5, 0xB0009D, 0xB00094, 0xC00105, 0xC000F8, 0xD00197, 0xD0018D, 0xD00174,
    0xD0017C, 0xF00379, 0xF00374, 0xA00008, 0xA00055, 0xA00054, 0xA00051, 0xB0009F, 0xB0009C,
    0xB0008F, 0xC00104, 0xC000F9, 0xD001AB, 0xD00191, 0xD00188, 0xD0017F, 0xE002D7, 0xE002C9,
    0xE002C4, 0xA00007, 0xB0009A, 0xA0004C, 0xA00049, 0xB0008D, 0xB00083, 0xC00100, 0xC000F5,
    0xD001AA, 0xD00196, 0xD0018A, 0xD00180, 0xE002DF, 0xD00167, 0xE002C6, 0xD00160, 0xB0000B,
    0xB0008B, 0xB00081, 0xA00043, 0xB0007D, 0xC000F7, 0xC000E9, 0xC000E5, 0xC000DB, 0xD00189,
    0xE002E7, 0xE002E1, 0xE002D0, 0xF00375, 0xF00372, 0xE001B7, 0xA00004, 0xC000F3, 0xB00078,
    0xB00076, 0xB00073, 0xC000E3, 0xC000DF, 0xD0018C, 0xE002EA, 0xE002E6, 0xE002E0, 0xE002D1,
    0xE002C8, 0xE002C2, 0xD000DF, 0xE001B4, 0xB00006, 0xC000CA, 0xC000E0, 0xC000DE, 0xC000DA,
    0xC000D8, 0xD00185, 0xD00182, 0xD0017D, 0xD0016C, 0xF00378, 0xE001BB, 0xE002C3, 0xE001B8,
    0xE001B5, 0x10006C0, 0xB00004, 0xE002EB, 0xC000D3, 0xC000D2, 0xC000D0, 0xD00172, 0xD0017B,
    0xE002DE, 0xE002D3, 0xE002CA, 0x10006C7, 0xF00373, 0xF0036D, 0xF0036C, 0x1100D83, 0xF00361,
    0xB00002, 0xD00179, 0xD00171, 0xB00066, 0xC000BB, 0xE002D6, 0xE002D2, 0xD00166, 0xE002C7,
    0xE002C5, 0xF00362, 0x10006C6, 0xF00367, 0x1100D82, 0xF00366, 0xE001B2, 0xB00000, 0x90000C,
    0x80000A, 0x800007, 0x90000B, 0x90000A, 0xA00011, 0xA0000B, 0xA00009, 0xB0000D, 0xB0000C,
    0xB0000A, 0xB00007, 0xB00005, 0xB00003, 0xB00001, 0x800003, 0x40000F, 0x40000D, 0x60002E,
    0x700050, 0x800092, 0x900106, 0x9000F8, 0xA001B2, 0xA001AA, 0xB0029D, 0xB0028D, 0xB00289,
    0xB0026D, 0xB00205, 0xC00408, 0x900058, 0x40000E, 0x40000C, 0x500015, 0x600026, 0x700047,
    0x800082, 0x80007A, 0x9000D8, 0x9000D1, 0x9000C6, 0xA00147, 0xA00159, 0xA0013F, 0xA00129,
    0xA00117, 0x80002A, 0x60002F, 0x500016, 0x600029, 0x70004A, 0x700044, 0x800080, 0x800078,
    0x9000DD, 0x9000CF, 0x9000C2, 0x9000B6, 0xA00154, 0xA0013B, 0xA00127, 0xB0021D, 0x700012,
    0x700051, 0x600027, 0x70004B, 0x700046, 0x800086, 0x80007D, 0x800074, 0x9000DC, 0x9000CC,
    0x9000BE, 0x9000B2, 0xA00145, 0xA00137, 0xA00125, 0xA0010F, 0x700010, 0x800093, 0x700048,
    0x700045, 0x800087, 0x80007F, 0x800076, 0x800070, 0x9000D2, 0x9000C8, 0x9000BC, 0xA00160,
    0xA00143, 0xA00132, 0xA0011D, 0xB0021C, 0x70000E, 0x900107, 0x700042, 0x800081, 0x80007E,
    0x800077, 0x800072, 0x9000D6, 0x9000CA, 0x9000C0, 0x9000B4, 0xA00155, 0xA0013D, 0xA0012D,
    0xA00119, 0xA00106, 0x70000C, 0x9000F9, 0x80007B, 0x800079, 0x800075, 0x800071, 0x9000D7,
    0x9000CE, 0x9000C3, 0x9000B9, 0xA0015B, 0xA0014A, 0xA00134, 0xA00123, 0xA00110, 0xB00208,
    0x70000A, 0xA001B3, 0x800073, 0x80006F, 0x80006D, 0x9000D3, 0x9000CB, 0x9000C4, 0x9000BB,
    0xA00161, 0xA0014C, 0xA00139, 0xA0012A, 0xA0011B, 0xB00213, 0xB0017D, 0x800011, 0xA001AB,
    0x9000D4, 0x9000D0, 0x9000CD, 0x9000C9, 0x9000C1, 0x9000BA, 0x9000B1, 0x9000A9, 0xA00140,
    0xA0012F, 0xA0011E, 0xA0010C, 0xB00202, 0xB00179, 0x800010, 0xA0014F, 0x9000C7, 0x9000C5,
    0x9000BF, 0x9000BD, 0x9000B5, 0x9000AE, 0xA0014D, 0xA00141, 0xA00131, 0xA00121, 0xA00113,
    0xB00209, 0xB0017B, 0xB00173, 0x80000B, 0xB0029C, 0x9000B8, 0x9000B7, 0x9000B3, 0x9000AF,
    0xA00158, 0xA0014B, 0xA0013A, 0xA00130, 0xA00122, 0xA00115, 0xB00212, 0xB0017F, 0xB00175,
    0xB0016E, 0x80000A, 0xB0028C, 0xA0015A, 0x9000AB, 0x9000A8, 0x9000A4, 0xA0013E, 0xA00135,
    0xA0012B, 0xA0011F, 0xA00114, 0xA00107, 0xB00201, 0xB00177, 0xB00170, 0xB0016A, 0x800006,
    0xB00288, 0xA00142, 0xA0013C, 0xA00138, 0xA00133, 0xA0012E, 0xA00124, 0xA0011C, 0xA0010D,
    0xA00105, 0xB00200, 0xB00178, 0xB00172, 0xB0016C, 0xB00167, 0x800004, 0xB0026C, 0xA0012C,
    0xA00128, 0xA00126, 0xA00120, 0xA0011A, 0xA00111, 0xA0010A, 0xB00203, 0xB0017C, 0xB00176,
    0xB00171, 0xB0016D, 0xB00169, 0xB00165, 0x800002, 0xC00409, 0xA00118, 0xA00116, 0xA00112,
    0xA0010B, 0xA00108, 0xA00103, 0xB0017E, 0xB0017A, 0xB00174, 0xB0016F, 0xB0016B, 0xB00168,
    0xB00166, 0xB00164, 0x800000, 0x80002B, 0x700014, 0x700013, 0x700011, 0x70000F, 0x70000D,
    0x70000B, 0x700009, 0x700007, 0x700006, 0x700004, 0x800007, 0x800005, 0x800003, 0x800001,
    0x400003,
};

typedef struct Mp3Table {
    int number, side, start;  // `side` numbers each way, from 0
} Mp3Table;

#define MP3_TABLES 15
static const Mp3Table mp3_tables[MP3_TABLES] = {
    {1, 2, 0},     {2, 3, 4},     {3, 3, 13},    {5, 4, 22},    {6, 4, 38},
    {7, 6, 54},    {8, 6, 90},    {9, 6, 126},   {10, 8, 162},  {11, 8, 226},
    {12, 8, 290},  {13, 16, 354}, {15, 16, 610}, {16, 16, 866}, {24, 16, 1122},
};
static const uint8_t mp3_more_bits[2][8] = {{1, 2, 3, 4, 6, 8, 10, 13}, {4, 5, 6, 7, 8, 9, 11, 13}};

// The first table for four numbers of 0 or 1: length (from bit 8) and code.
// The second one writes 15 less the four bits.
static const uint16_t mp3_fours[16] = {0x101, 0x405, 0x404, 0x505, 0x406, 0x605, 0x504, 0x604,
                                       0x407, 0x503, 0x506, 0x600, 0x507, 0x602, 0x603, 0x601};

// The widths of the scale factor bands, by rate: 44100, 48000, 32000,
// 22050, 24000, 16000, 11025, 12000, 8000. The last of each has no scale
// factor.
static const uint8_t mp3_long_widths[9][22] = {
    {4, 4, 4, 4, 4, 4, 6, 6, 8, 8, 10, 12, 16, 20, 24, 28, 34, 42, 50, 54, 76, 158},
    {4, 4, 4, 4, 4, 4, 6, 6, 6, 8, 10, 12, 16, 18, 22, 28, 34, 40, 46, 54, 54, 192},
    {4, 4, 4, 4, 4, 4, 6, 6, 8, 10, 12, 16, 20, 24, 30, 38, 46, 56, 68, 84, 102, 26},
    {6, 6, 6, 6, 6, 6, 8, 10, 12, 14, 16, 20, 24, 28, 32, 38, 46, 52, 60, 68, 58, 54},
    {6, 6, 6, 6, 6, 6, 8, 10, 12, 14, 16, 18, 22, 26, 32, 38, 46, 54, 62, 70, 76, 36},
    {6, 6, 6, 6, 6, 6, 8, 10, 12, 14, 16, 20, 24, 28, 32, 38, 46, 52, 60, 68, 58, 54},
    {6, 6, 6, 6, 6, 6, 8, 10, 12, 14, 16, 20, 24, 28, 32, 38, 46, 52, 60, 68, 58, 54},
    {6, 6, 6, 6, 6, 6, 8, 10, 12, 14, 16, 20, 24, 28, 32, 38, 46, 52, 60, 68, 58, 54},
    {12, 12, 12, 12, 12, 12, 16, 20, 24, 28, 32, 40, 48, 56, 64, 76, 90, 2, 2, 2, 2, 2},
};
static const uint8_t mp3_short_widths[9][13] = {
    {4, 4, 4, 4, 6, 8, 10, 12, 14, 18, 22, 30, 56}, {4, 4, 4, 4, 6, 6, 10, 12, 14, 16, 20, 26, 66},
    {4, 4, 4, 4, 6, 8, 12, 16, 20, 26, 34, 42, 12}, {4, 4, 4, 6, 6, 8, 10, 14, 18, 26, 32, 42, 18},
    {4, 4, 4, 6, 8, 10, 12, 14, 18, 24, 32, 44, 12}, {4, 4, 4, 6, 8, 10, 12, 14, 18, 24, 30, 40, 18},
    {4, 4, 4, 6, 8, 10, 12, 14, 18, 24, 30, 40, 18}, {4, 4, 4, 6, 8, 10, 12, 14, 18, 24, 30, 40, 18},
    {8, 8, 8, 12, 16, 20, 24, 28, 36, 2, 2, 2, 26},
};
static const int mp3_rates[9] = {44100, 48000, 32000, 22050, 24000, 16000, 11025, 12000, 8000};
// In thousands of bits a second: MPEG-1's, then the others'.
static const int mp3_bitrates[2][14] = {
    {32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320},
    {8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160},
};
// What `preflag` adds to the scale factors of the high bands.
static const uint8_t mp3_raised[22] = {0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 3, 2, 0};
// The bits of MPEG-1's scale factors, the low bands' and the high ones'.
static const uint8_t mp3_factor_bits[16][2] = {{0, 0}, {0, 1}, {0, 2}, {0, 3}, {3, 0}, {1, 1},
                                               {1, 2}, {1, 3}, {2, 1}, {2, 2}, {2, 3}, {3, 1},
                                               {3, 2}, {3, 3}, {4, 2}, {4, 3}};

// The scale factor bands of a kind of block. A short block has each band
// three times, once for each of its transforms.
typedef struct Mp3Bands {
    int count, scaled;  // all of them, and those with a scale factor
    int start[MP3_BANDS + 1];
    float quiet[MP3_BANDS];                // the least energy heard
    float spread[MP3_BANDS][MP3_BANDS];    // how much of [from] hides [at]
    float strength[MP3_BANDS][2];          // hidden under a hiss, under a tone
} Mp3Bands;

// One channel of a granule.
typedef struct Mp3Granule {
    int type;  // 0 long, 1 before a short one, 2 short, 3 after a short one
    const Mp3Bands *bands;
    float lines[MP3_LINES];
    float power[MP3_LINES];  // |line|^(3/4)
    float energy[MP3_BANDS];
    float allowed[MP3_BANDS];
    int32_t numbers[MP3_LINES];
    bool silent[MP3_BANDS];
    int wanted;  // the bits its noise needs to stay unheard
    // What the frame says of it.
    int gain;  // 210 is a step of 1; 4 more double it
    int factors[MP3_BANDS];
    int window_gain[3];
    int factor_scale, raised, compress;
    int factor_bits[4], factor_length;
    int pairs, fours, second_fours, tables[3], regions[2];
} Mp3Granule;

typedef struct Mp3 {
    int channels, granules, rate_index;
    bool first_version;  // MPEG-1
    float filters[32][64];
    float window[512];
    float long_cosines[18][36], short_cosines[6][12];
    float blocks[4][36];
    float turn[8], keep[8];
    float steps[640];         // 2^(index / 4), from -320
    float steps_down[640];    // 2^(-3 index / 16)
    float cubes[MP3_LARGEST + 2];  // n^(4/3)
    uint8_t lengths[MP3_TABLES][256];  // with the signs' bits
    Mp3Bands long_bands, short_bands;
    int highest;  // the lines from here on are left out
    float recent[2][512];
    int recent_at;
    float split[2][3][18][32];  // the granule before, this one, the next
    float loudness[2][3];       // of the last thirds of granules
    bool sudden[3];             // this granule, the next, the one after
    int last_type;
    Mp3Granule parts[2][2];     // the frame's granules, by channel
    Mp3Granule joined[2][2];    // the same as the channels' middle and difference
} Mp3;

static float *mp3_step(Mp3 *mp3, int quarter) {
    return &mp3->steps[quarter + 320];
}

static double sound_bark(double hertz) {
    return 13.0 * atan(0.00076 * hertz) + 3.5 * atan(hertz / 7500.0 * (hertz / 7500.0));
}

// The energy of a line at the edge of hearing, a full wave being 1 and as
// loud as 96 dB. (High sounds are harder to hear than that, but some listen
// louder: they are kept when they are loud.)
static double sound_quiet(double hertz) {
    double k = fmax(hertz, 20.0) / 1000.0;
    double decibels = 3.64 * pow(k, -0.8) - 6.5 * exp(-0.6 * (k - 3.3) * (k - 3.3)) +
                      0.001 * k * k * k * k;
    return pow(10.0, (fmin(decibels, 50.0) - 96.0) / 10.0);
}

static void mp3_set_bands(Mp3Bands *bands, const uint8_t *widths, int count, int times, int rate) {
    int lines = MP3_LINES / times;
    bands->count = count * times;
    bands->scaled = bands->count - times;
    double middles[MP3_BANDS];
    int line = 0, at = 0;
    for (int band = 0; band < count; band++) {
        double hertz = (double)rate / 2.0 / lines;
        double quiet = 1.0;
        for (int index = 0; index < widths[band]; index++) {
            quiet = fmin(quiet, sound_quiet((line + index + 0.5) * hertz));
        }
        for (int window = 0; window < times; window++) {
            int entry = band * times + window;
            bands->start[entry] = at;
            at += widths[band];
            middles[entry] = sound_bark((line + widths[band] / 2.0) * hertz);
            bands->quiet[entry] = (float)(quiet * widths[band]);
            // How far under a sound its noise must be: farther under a tone
            // than under a hiss, and under low sounds, whose noise is heard
            // best, than under high ones.
            double hiss = fmax(18.0 - 0.6 * middles[entry], 5.0);
            double tone = 26.0 - 0.4 * middles[entry];
            bands->strength[entry][0] = (float)pow(10.0, -hiss / 10.0);
            bands->strength[entry][1] = (float)pow(10.0, -tone / 10.0);
        }
        line += widths[band];
    }
    bands->start[bands->count] = at;
    for (int from = 0; from < bands->count; from++) {
        for (int to = 0; to < bands->count; to++) {
            // 27 dB less for each bark below, 12 for each bark above.
            double away = middles[to] - middles[from];
            double decibels = from == to ? 0.0 : away < 0 ? 27.0 * away : -12.0 * away - 3.0;
            bands->spread[from][to] =
                from % times != to % times ? 0.0f : (float)pow(10.0, decibels / 10.0);
        }
    }
}

static void mp3_prepare(Mp3 *mp3, int rate, int channels, int bitrate) {
    const double pi = 3.14159265358979323846;
    mp3->channels = channels;
    mp3->rate_index = 0;
    while (mp3_rates[mp3->rate_index] != rate) {
        mp3->rate_index++;
    }
    mp3->first_version = mp3->rate_index < 3;
    mp3->granules = mp3->first_version ? 2 : 1;
    for (int index = 0; index < 512; index++) {
        double value = mp3_window[index <= 256 ? index : 512 - index] / 65536.0 / 32.0;
        mp3->window[index] = (float)(index / 64 % 2 == 0 ? value : -value);
    }
    for (int band = 0; band < 32; band++) {
        for (int index = 0; index < 64; index++) {
            mp3->filters[band][index] = (float)cos((2 * band + 1) * (index - 16) * pi / 64.0);
        }
    }
    for (int index = 0; index < 36; index++) {
        double wave = sin(pi / 36.0 * (index + 0.5));
        mp3->blocks[0][index] = (float)wave;
        mp3->blocks[1][index] = (float)(index < 18   ? wave
                                        : index < 24 ? 1.0
                                        : index < 30 ? sin(pi / 12.0 * (index - 18 + 0.5))
                                                     : 0.0);
        mp3->blocks[2][index] = index < 12 ? (float)sin(pi / 12.0 * (index + 0.5)) : 0.0f;
        for (int line = 0; line < 18; line++) {
            mp3->long_cosines[line][index] =
                (float)(cos(pi / 72.0 * (2 * index + 19) * (2 * line + 1)) / 9.0);
        }
    }
    for (int index = 0; index < 36; index++) {
        mp3->blocks[3][index] = mp3->blocks[1][35 - index];
    }
    for (int line = 0; line < 6; line++) {
        for (int index = 0; index < 12; index++) {
            mp3->short_cosines[line][index] =
                (float)(cos(pi / 24.0 * (2 * index + 7) * (2 * line + 1)) / 3.0);
        }
    }
    static const double mixes[8] = {-0.6, -0.535, -0.33, -0.185, -0.095, -0.041, -0.0142, -0.0037};
    for (int index = 0; index < 8; index++) {
        mp3->keep[index] = (float)(1.0 / sqrt(1.0 + mixes[index] * mixes[index]));
        mp3->turn[index] = (float)(mixes[index] / sqrt(1.0 + mixes[index] * mixes[index]));
    }
    for (int index = 0; index < 640; index++) {
        mp3->steps[index] = (float)pow(2.0, (index - 320) / 4.0);
        mp3->steps_down[index] = (float)pow(2.0, -(index - 320) * 3.0 / 16.0);
    }
    for (int number = 0; number < MP3_LARGEST + 2; number++) {
        mp3->cubes[number] = (float)pow(number, 4.0 / 3.0);
    }
    for (int table = 0; table < MP3_TABLES; table++) {
        const Mp3Table *is = &mp3_tables[table];
        for (int first = 0; first < is->side; first++) {
            for (int second = 0; second < is->side; second++) {
                mp3->lengths[table][first * 16 + second] =
                    (uint8_t)((mp3_codes[is->start + first * is->side + second] >> 20) +
                              (first > 0) + (second > 0));
            }
        }
    }
    mp3_set_bands(&mp3->long_bands, mp3_long_widths[mp3->rate_index], 22, 1, rate);
    mp3_set_bands(&mp3->short_bands, mp3_short_widths[mp3->rate_index], 13, 3, rate);
    // With few bits, the highest sounds are left out, so that the others
    // sound better.
    static const double heights[8][2] = {{0, 2500},    {32, 6000},   {64, 11000},  {96, 15000},
                                         {128, 16500}, {192, 19000}, {256, 20000}, {1000, 20500}};
    double each = bitrate * (channels == 1 ? 1.7 : 1.0);
    int step = 0;
    while (heights[step + 1][0] < each) {
        step++;
    }
    double part = (each - heights[step][0]) / (heights[step + 1][0] - heights[step][0]);
    double hertz = heights[step][1] + part * (heights[step + 1][1] - heights[step][1]);
    double highest = hertz / (rate / 2.0) * MP3_LINES;
    mp3->highest = highest >= MP3_LINES ? MP3_LINES : (int)highest / 6 * 6;
}

// ----- From samples to lines ----------------------------------------------------------

// The next 18 times 32 samples of `channel`, cut into 32 bands. `total`
// samples a channel are there; past them, silence.
static void mp3_split(Mp3 *mp3, const SoundSamples *samples, int64_t from, int64_t total, int channel,
                      float out[18][32]) {
    float *recent = mp3->recent[channel];
    int at = mp3->recent_at;
    for (int slot = 0; slot < 18; slot++) {
        // The newest sample first, in a ring of 512.
        for (int index = 0; index < 32; index++) {
            int64_t frame = from + slot * 32 + index;
            double sample =
                frame >= 0 && frame < total ? sound_sample(samples, frame, channel) : 0.0;
            at = (at - 1) & 511;
            // Not a number: silence, as for the other formats.
            recent[at] = sample > 1.0 ? 1.0f : sample < -1.0 ? -1.0f : sample == sample ? (float)sample : 0.0f;
        }
        float folded[64];
        for (int index = 0; index < 64; index++) {
            float sum = 0;
            for (int part = index; part < 512; part += 64) {
                sum += mp3->window[part] * recent[(at + part) & 511];
            }
            folded[index] = sum;
        }
        for (int band = 0; band < 32; band++) {
            float sum = 0;
            for (int index = 0; index < 64; index++) {
                sum += mp3->filters[band][index] * folded[index];
            }
            // Every other band comes out upside down.
            out[slot][band] = (slot & band & 1) != 0 ? -sum : sum;
        }
    }
    if (channel == mp3->channels - 1) {
        mp3->recent_at = at;
    }
}

// Whether a sound starts suddenly in the granule read last: marks the
// block whose short transforms keep it apart from what comes before.
static void mp3_listen(Mp3 *mp3) {
    mp3->sudden[0] = mp3->sudden[1];
    mp3->sudden[1] = mp3->sudden[2];
    mp3->sudden[2] = false;
    for (int channel = 0; channel < mp3->channels; channel++) {
        float *before = mp3->loudness[channel];
        for (int third = 0; third < 3; third++) {
            float energy = 0;
            for (int slot = third * 6; slot < third * 6 + 6; slot++) {
                for (int band = 2; band < 32; band++) {
                    float value = mp3->split[channel][2][slot][band];
                    energy += value * value;
                }
            }
            float loudest = fmaxf(before[0], fmaxf(before[1], before[2]));
            if (energy > 1e-5f && energy > 8.0f * loudest) {
                mp3->sudden[third < 2 ? 1 : 2] = true;
            }
            before[0] = before[1];
            before[1] = before[2];
            before[2] = energy;
        }
    }
}

// The 576 lines of a granule, of the bands before it and its own.
static void mp3_lines(const Mp3 *mp3, float before[18][32], float now[18][32], Mp3Granule *granule) {
    float *lines = granule->lines;
    const float *shape = mp3->blocks[granule->type];
    for (int band = 0; band < 32; band++) {
        float joined[36];
        for (int slot = 0; slot < 18; slot++) {
            joined[slot] = before[slot][band];
            joined[18 + slot] = now[slot][band];
        }
        float *out = lines + band * 18;
        if (granule->type != MP3_SHORT) {
            for (int index = 0; index < 36; index++) {
                joined[index] *= shape[index];
            }
            for (int line = 0; line < 18; line++) {
                float sum = 0;
                for (int index = 0; index < 36; index++) {
                    sum += joined[index] * mp3->long_cosines[line][index];
                }
                out[line] = sum;
            }
            continue;
        }
        for (int window = 0; window < 3; window++) {
            for (int line = 0; line < 6; line++) {
                float sum = 0;
                for (int index = 0; index < 12; index++) {
                    sum += joined[6 + 6 * window + index] * shape[index] *
                           mp3->short_cosines[line][index];
                }
                out[line * 3 + window] = sum;
            }
        }
    }
    if (granule->type != MP3_SHORT) {
        granule->bands = &mp3->long_bands;
        // What leaked from a band into the next one is taken out.
        for (int band = 1; band < 32; band++) {
            for (int index = 0; index < 8; index++) {
                float *low = &lines[band * 18 - 1 - index], *high = &lines[band * 18 + index];
                float kept = *low;
                *low = kept * mp3->keep[index] + *high * mp3->turn[index];
                *high = *high * mp3->keep[index] - kept * mp3->turn[index];
            }
        }
        for (int line = mp3->highest; line < MP3_LINES; line++) {
            lines[line] = 0;
        }
        return;
    }
    // Written transform by transform within each scale factor band.
    const Mp3Bands *bands = granule->bands = &mp3->short_bands;
    float mixed[MP3_LINES];
    memcpy(mixed, lines, sizeof mixed);
    int from = 0;
    for (int band = 0; band < bands->count; band += 3) {
        int width = bands->start[band + 1] - bands->start[band];
        for (int window = 0; window < 3; window++) {
            for (int index = 0; index < width; index++) {
                int line = (from + index) * 3 + window;
                lines[bands->start[band + window] + index] = line < mp3->highest ? mixed[line] : 0;
            }
        }
        from += width;
    }
}

// ----- What the ear misses ------------------------------------------------------------

static void mp3_measure(Mp3Granule *granule) {
    const Mp3Bands *bands = granule->bands;
    for (int band = 0; band < bands->count; band++) {
        float sum = 0;
        for (int line = bands->start[band]; line < bands->start[band + 1]; line++) {
            float value = granule->lines[line];
            sum += value * value;
            granule->power[line] = sqrtf(fabsf(value) * sqrtf(fabsf(value)));
        }
        granule->energy[band] = sum;
    }
}

// The noise each band may have.
static void mp3_allowed(Mp3Granule *granule) {
    const Mp3Bands *bands = granule->bands;
    float hiding[MP3_BANDS];
    for (int band = 0; band < bands->count; band++) {
        // A tone is a few loud lines among quiet ones: the mean of the
        // roots of a hiss's lines is 0.8 of the root of their mean, a
        // tone's much less.
        int width = bands->start[band + 1] - bands->start[band];
        float sum = 0;
        for (int line = bands->start[band]; line < bands->start[band + 1]; line++) {
            sum += fabsf(granule->lines[line]);
        }
        float even = granule->energy[band] > 0
                         ? sum / sqrtf(granule->energy[band] * (float)width)
                         : 1.0f;
        float tone = fminf(fmaxf((0.75f - even) / 0.35f, 0.0f), 1.0f);
        const float *strength = bands->strength[band];
        hiding[band] =
            granule->energy[band] * (strength[1] * tone + strength[0] * (1.0f - tone));
    }
    for (int band = 0; band < bands->count; band++) {
        float most = bands->quiet[band];
        for (int from = 0; from < bands->count; from++) {
            most = fmaxf(most, hiding[from] * bands->spread[from][band]);
        }
        granule->allowed[band] = most;
    }
}

// About how many bits keep the noise of `granule` as allowed.
static float mp3_weight(const Mp3Granule *granule) {
    float sum = 0;
    for (int band = 0; band < granule->bands->count; band++) {
        if (granule->energy[band] > granule->allowed[band]) {
            sum += (float)(granule->bands->start[band + 1] - granule->bands->start[band]) *
                   log2f(granule->energy[band] / granule->allowed[band]);
        }
    }
    return sum;
}

// ----- Steps --------------------------------------------------------------------------

// The noise of `band` when its step is `step` quarters of a doubling.
static float mp3_noise(Mp3 *mp3, const Mp3Granule *granule, int band, int step) {
    float down = mp3->steps_down[step + 320], up = *mp3_step(mp3, step), noise = 0;
    for (int line = granule->bands->start[band]; line < granule->bands->start[band + 1]; line++) {
        float scaled = granule->power[line] * down + 0.4054f;
        if (scaled >= MP3_LARGEST + 1) {
            return INFINITY;
        }
        float away = fabsf(granule->lines[line]) - mp3->cubes[(int)scaled] * up;
        noise += away * away;
    }
    return noise;
}

// The quarters of a doubling taken off the step of `band`.
static int mp3_finer(const Mp3Granule *granule, int band) {
    const Mp3Bands *bands = granule->bands;
    if (granule->type == MP3_SHORT) {
        return 8 * granule->window_gain[band % 3] +
               (granule->factors[band] << (1 + granule->factor_scale));
    }
    int raised = granule->raised && band < bands->scaled ? mp3_raised[band] : 0;
    return (granule->factors[band] + raised) << (1 + granule->factor_scale);
}

// The most a scale factor can be.
static int mp3_factor_limit(const Mp3Granule *granule, int band) {
    return band < (granule->type == MP3_SHORT ? 18 : 11) ? 15 : 7;
}

// How many bits write numbers up to `most`.
static int mp3_bits_for(int most) {
    int bits = 0;
    while (most >> bits != 0) {
        bits++;
    }
    return bits;
}

// The groups of scale factors of the same length: where each ends.
static const int *mp3_factor_groups(const Mp3 *mp3, const Mp3Granule *granule) {
    static const int groups[4][4] = {
        {11, 21, 21, 21}, {18, 36, 36, 36}, {6, 11, 16, 21}, {9, 18, 27, 36}};
    return groups[(mp3->first_version ? 0 : 2) + (granule->type == MP3_SHORT)];
}

// Chooses the bits of the scale factors.
static void mp3_set_factors(const Mp3 *mp3, Mp3Granule *granule) {
    const int *ends = mp3_factor_groups(mp3, granule);
    int needed[4], from = 0;
    for (int group = 0; group < 4; group++) {
        int most = 0;
        for (int band = from; band < ends[group]; band++) {
            most = granule->factors[band] > most ? granule->factors[band] : most;
        }
        needed[group] = mp3_bits_for(most);
        from = ends[group];
    }
    if (mp3->first_version) {
        int least = INT_MAX;
        for (int choice = 0; choice < 16; choice++) {
            const uint8_t *bits = mp3_factor_bits[choice];
            int length = bits[0] * ends[0] + bits[1] * (ends[1] - ends[0]);
            if (bits[0] >= needed[0] && bits[1] >= needed[1] && length < least) {
                least = length;
                granule->compress = choice;
            }
        }
        granule->factor_bits[0] = mp3_factor_bits[granule->compress][0];
        granule->factor_bits[1] = mp3_factor_bits[granule->compress][1];
        granule->factor_bits[2] = granule->factor_bits[3] = 0;
    } else {
        memcpy(granule->factor_bits, needed, sizeof needed);
        granule->compress =
            ((needed[0] * 5 + needed[1]) << 4) + (needed[2] << 2) + needed[3];
    }
    granule->factor_length = 0;
    from = 0;
    for (int group = 0; group < 4; group++) {
        granule->factor_length += granule->factor_bits[group] * (ends[group] - from);
        from = ends[group];
    }
}

// Gives each band the coarsest step whose noise is allowed.
static void mp3_plan(Mp3 *mp3, Mp3Granule *granule) {
    const Mp3Bands *bands = granule->bands;
    int wanted[MP3_BANDS], coarsest = INT_MIN;
    for (int band = 0; band < bands->count; band++) {
        float allowed = granule->allowed[band], energy = granule->energy[band];
        granule->silent[band] = energy <= allowed;
        granule->factors[band] = 0;
        if (granule->silent[band]) {
            continue;
        }
        // A guess from how rounding errors spread, then the exact answer.
        float roots = 0;
        for (int line = bands->start[band]; line < bands->start[band + 1]; line++) {
            roots += sqrtf(fabsf(granule->lines[line]));
        }
        int step = (int)floorf(log2f(allowed * 6.75f / fmaxf(roots, 1e-20f)) * (4.0f / 1.5f));
        step = step < -200 ? -200 : step > 40 ? 40 : step;
        if (mp3_noise(mp3, granule, band, step) > allowed) {
            do {
                step--;
            } while (step > -200 && mp3_noise(mp3, granule, band, step) > allowed);
        } else {
            while (step < 40 && mp3_noise(mp3, granule, band, step + 1) <= allowed) {
                step++;
            }
        }
        wanted[band] = step;
        if (band < bands->scaled || coarsest == INT_MIN) {
            coarsest = step > coarsest ? step : coarsest;
        }
    }
    granule->window_gain[0] = granule->window_gain[1] = granule->window_gain[2] = 0;
    granule->factor_scale = granule->raised = 0;
    if (coarsest == INT_MIN) {
        granule->gain = 210;
        mp3_set_factors(mp3, granule);
        return;
    }
    granule->gain = 210 + coarsest;
    if (granule->type == MP3_SHORT) {
        for (int window = 0; window < 3; window++) {
            int least = 56;
            for (int band = window; band < bands->count; band += 3) {
                if (!granule->silent[band] && coarsest - wanted[band] < least) {
                    least = coarsest - wanted[band];
                }
            }
            granule->window_gain[window] = least < 0 ? 0 : least / 8 > 7 ? 7 : least / 8;
        }
    }
    // The first way to write the scale factors in which they fit; in the
    // last one, they are cut.
    for (int way = 0; way < 4; way++) {
        granule->factor_scale = way >> 1;
        granule->raised = way & 1;
        if (granule->raised && (granule->type == MP3_SHORT || !mp3->first_version)) {
            continue;
        }
        bool fits = true;
        for (int band = 0; band < bands->scaled; band++) {
            granule->factors[band] = 0;
            if (granule->silent[band]) {
                continue;
            }
            int unit = 2 << granule->factor_scale;
            int finer = coarsest - wanted[band] - mp3_finer(granule, band);
            int factor = finer > 0 ? (finer + unit - 1) / unit : 0;
            int limit = mp3_factor_limit(granule, band);
            if (factor > limit) {
                fits = false;
                factor = limit;
            }
            granule->factors[band] = factor;
        }
        if (fits) {
            break;
        }
    }
    if (granule->raised && (granule->type == MP3_SHORT || !mp3->first_version)) {
        granule->raised = 0;
    }
    mp3_set_factors(mp3, granule);
}

// ----- Bits ---------------------------------------------------------------------------

// The shortest table for the pairs of bands `from` to `to`, whose largest
// number is `most`. `sums` holds each table's bits before each band, and
// `large` how many numbers from 15 on. Gives its bits.
static int mp3_table(int from, int to, int most, int sums[MP3_TABLES][MP3_BANDS + 1],
                     const int *large, int *number) {
    *number = 0;
    if (most == 0) {
        return 0;
    }
    int least = INT_MAX;
    if (most > 15) {
        for (int kind = 0; kind < 2; kind++) {
            int more = 0;
            while (mp3_more_bits[kind][more] < mp3_bits_for(most - 15)) {
                more++;
            }
            int bits = sums[13 + kind][to] - sums[13 + kind][from] +
                       mp3_more_bits[kind][more] * (large[to] - large[from]);
            if (bits < least) {
                least = bits;
                *number = 16 + 8 * kind + more;
            }
        }
        return least;
    }
    // The tables just large enough: two or three of the same size.
    int side = 0;
    for (int table = 0; table < 13; table++) {
        if (mp3_tables[table].side <= most || (side != 0 && mp3_tables[table].side != side)) {
            continue;
        }
        side = mp3_tables[table].side;
        int bits = sums[table][to] - sums[table][from];
        if (bits < least) {
            least = bits;
            *number = mp3_tables[table].number;
        }
    }
    return least;
}

// Rounds the lines to `granule`'s steps, chooses the tables, and gives the
// bits they take, with the scale factors: INT_MAX when a number is too
// large.
static int mp3_count(Mp3 *mp3, Mp3Granule *granule) {
    const Mp3Bands *bands = granule->bands;
    int32_t *numbers = granule->numbers;
    int most[MP3_BANDS];
    int last = 0;  // past the last number that is not 0
    int last_large = 0;  // past the last number above 1
    for (int band = 0; band < bands->count; band++) {
        int from = bands->start[band], to = bands->start[band + 1];
        most[band] = 0;
        if (granule->silent[band]) {
            memset(numbers + from, 0, sizeof *numbers * (size_t)(to - from));
            continue;
        }
        float down = mp3->steps_down[granule->gain - 210 - mp3_finer(granule, band) + 320];
        float largest = 0;
        for (int line = from; line < to; line++) {
            largest = fmaxf(largest, granule->power[line]);
        }
        if (largest * down + 0.4054f >= MP3_LARGEST + 1) {
            return INT_MAX;
        }
        for (int line = from; line < to; line++) {
            numbers[line] = (int32_t)(granule->power[line] * down + 0.4054f);
        }
        most[band] = (int)(largest * down + 0.4054f);
        if (most[band] > 0) {
            for (int line = to - 1; line >= from; line--) {
                if (numbers[line] != 0) {
                    last = line + 1;
                    break;
                }
            }
        }
        if (most[band] > 1) {
            for (int line = to - 1; line >= from; line--) {
                if (numbers[line] > 1) {
                    last_large = line + 1;
                    break;
                }
            }
        }
    }
    // First pairs, then fours of 0 and 1, then nothing but 0.
    int pairs_end = (last_large + 1) & ~1;
    int fours_end = pairs_end + ((last - pairs_end + 3) & ~3);
    if (fours_end > MP3_LINES) {
        // The fours end with the lines: a pair more goes before them.
        pairs_end += 2;
        fours_end = pairs_end + ((last - pairs_end + 3) & ~3);
    }
    granule->pairs = pairs_end / 2;
    granule->fours = (fours_end - pairs_end) / 4;
    int first = 0, second = 0;
    for (int line = pairs_end; line < fours_end; line += 4) {
        int four = numbers[line] << 3 | numbers[line + 1] << 2 | numbers[line + 2] << 1 |
                   numbers[line + 3];
        int signs = numbers[line] + numbers[line + 1] + numbers[line + 2] + numbers[line + 3];
        first += (mp3_fours[four] >> 8) + signs;
        second += 4 + signs;
    }
    granule->second_fours = second < first;
    int bits = granule->factor_length + (second < first ? second : first);
    granule->tables[0] = granule->tables[1] = granule->tables[2] = 0;
    granule->regions[0] = granule->regions[1] = 0;
    if (pairs_end == 0) {
        return bits;
    }
    // Each table's bits up to each band.
    int sums[MP3_TABLES][MP3_BANDS + 1];
    int large[MP3_BANDS + 1] = {0};
    int used = 0;
    for (int table = 0; table < MP3_TABLES; table++) {
        sums[table][0] = 0;
    }
    while (used < bands->count && bands->start[used] < pairs_end) {
        int from = bands->start[used];
        int to = bands->start[used + 1] < pairs_end ? bands->start[used + 1] : pairs_end;
        uint8_t pairs[128];
        int count = 0, larger = 0;
        for (int line = from; line < to; line += 2) {
            int one = numbers[line], two = numbers[line + 1];
            larger += (one >= 15) + (two >= 15);
            pairs[count++] = (uint8_t)((one < 15 ? one : 15) * 16 + (two < 15 ? two : 15));
        }
        large[used + 1] = large[used] + larger;
        for (int table = 0; table < MP3_TABLES; table++) {
            int sum = 0;
            if (mp3_tables[table].side > (most[used] < 15 ? most[used] : 15)) {
                const uint8_t *lengths = mp3->lengths[table];
                for (int pair = 0; pair < count; pair++) {
                    sum += lengths[pairs[pair]];
                }
            }
            sums[table][used + 1] = sums[table][used] + sum;
        }
        used++;
    }
    // The pairs are cut in three, each with its table.
    int least = INT_MAX;
    bool fixed = granule->type != 0;
    int first_from = fixed ? (granule->type == MP3_SHORT ? 9 : 8) : 1;
    int first_to = fixed ? first_from : 16;
    for (int one = first_from; one <= first_to; one++) {
        int tables[3];
        int end = one < used ? one : used, peak = 0;
        for (int band = 0; band < end; band++) {
            peak = most[band] > peak ? most[band] : peak;
        }
        int start_bits = mp3_table(0, end, peak, sums, large, &tables[0]);
        if (start_bits >= least) {
            break;
        }
        int peaks[MP3_BANDS + 1] = {0};  // the largest from each band on
        for (int band = used - 1; band >= end; band--) {
            peaks[band] = most[band] > peaks[band + 1] ? most[band] : peaks[band + 1];
        }
        peak = 0;
        int seen = end;
        for (int two = 1; two <= (fixed ? 1 : 8); two++) {
            // (Of 22 bands: `one` and `two` may not go past them.)
            if (!fixed && one + two > 22) {
                break;
            }
            int middle = fixed || one + two > used ? used : one + two;
            for (; seen < middle; seen++) {
                peak = most[seen] > peak ? most[seen] : peak;
            }
            int total = start_bits + mp3_table(end, middle, peak, sums, large, &tables[1]) +
                        mp3_table(middle, used, peaks[middle], sums, large, &tables[2]);
            if (total < least) {
                least = total;
                granule->regions[0] = one - 1;
                granule->regions[1] = two - 1;
                memcpy(granule->tables, tables, sizeof tables);
            }
            if (middle == used) {
                break;
            }
        }
        if (end == used) {
            break;
        }
    }
    return bits + least;
}

// Moves the steps of `granule` together until it takes at most `most` bits;
// with `more`, also makes them finer while it does. Gives its bits.
static int mp3_fit(Mp3 *mp3, Mp3Granule *granule, int most, bool more) {
    if (more) {
        for (int band = 0; band < granule->bands->count; band++) {
            granule->silent[band] = false;
        }
    }
    int lines = 0;
    for (int band = 0; band < granule->bands->count; band++) {
        if (!granule->silent[band] && granule->energy[band] > 0) {
            lines += granule->bands->start[band + 1] - granule->bands->start[band];
        }
    }
    int lowest = 0, bits = mp3_count(mp3, granule);
    if (lines == 0) {
        return bits;
    }
    // Four quarters are about a bit for each line that is not 0: a jump to
    // about the right place, then one at a time.
    int fits = INT_MAX;
    if (bits > most || more) {
        for (int turn = 0; turn < 24; turn++) {
            int gain = granule->gain;
            if (bits <= most) {
                fits = gain < fits ? gain : fits;
            } else {
                lowest = gain + 1 > lowest ? gain + 1 : lowest;
            }
            if (lowest >= fits || (fits != INT_MAX && !more && fits == gain && turn > 4)) {
                break;
            }
            int jump = bits == INT_MAX ? 8 : (bits - most) * 4 / lines;
            int next = gain + (jump != 0 ? jump : bits > most ? 1 : -1);
            if (fits != INT_MAX && next >= fits) {
                next = fits - 1;
            }
            next = next < lowest ? lowest : next > 255 ? 255 : next;
            if (next == gain) {
                break;
            }
            granule->gain = next;
            bits = mp3_count(mp3, granule);
        }
        if (fits != INT_MAX && granule->gain != fits) {
            granule->gain = fits;
            bits = mp3_count(mp3, granule);
        }
    }
    while (bits > most && granule->gain < 255) {
        granule->gain++;
        bits = mp3_count(mp3, granule);
    }
    if (bits > most) {
        // Scale factors alone are too many: silence.
        for (int band = 0; band < granule->bands->count; band++) {
            granule->silent[band] = true;
            granule->factors[band] = 0;
        }
        granule->raised = 0;
        mp3_set_factors(mp3, granule);
        bits = mp3_count(mp3, granule);
    }
    return bits;
}

static void mp3_write_granule(const Mp3 *mp3, SoundBits *out, const Mp3Granule *granule) {
    const Mp3Bands *bands = granule->bands;
    const int *ends = mp3_factor_groups(mp3, granule);
    int band = 0;
    for (int group = 0; group < 4; group++) {
        for (; band < ends[group]; band++) {
            if (granule->factor_bits[group] > 0) {
                sound_bits(out, (uint32_t)granule->factors[band], granule->factor_bits[group]);
            }
        }
    }
    int first_end, second_end;
    if (granule->type == 0) {
        first_end = bands->start[granule->regions[0] + 1];
        second_end = bands->start[granule->regions[0] + granule->regions[1] + 2];
    } else {
        first_end = bands->start[granule->type == MP3_SHORT ? 9 : 8];
        second_end = MP3_LINES;
    }
    const int32_t *numbers = granule->numbers;
    const float *lines = granule->lines;
    for (int line = 0; line < granule->pairs * 2; line += 2) {
        int number = granule->tables[line < first_end ? 0 : line < second_end ? 1 : 2];
        if (number == 0) {
            continue;
        }
        int index = 0, more = 0;
        if (number >= 16) {
            index = number >= 24 ? 14 : 13;
            more = mp3_more_bits[number >= 24][number & 7];
        } else {
            while (mp3_tables[index].number != number) {
                index++;
            }
        }
        const Mp3Table *table = &mp3_tables[index];
        int one = numbers[line], two = numbers[line + 1];
        int shown_one = one < 15 ? one : 15, shown_two = two < 15 ? two : 15;
        uint32_t code = mp3_codes[table->start + shown_one * table->side + shown_two];
        sound_bits(out, code & 0xFFFFF, (int)(code >> 20));
        for (int side = 0; side < 2; side++) {
            int value = numbers[line + side];
            if (value >= 15 && more > 0) {
                sound_bits(out, (uint32_t)(value - 15), more);
            }
            if (value > 0) {
                sound_bits(out, lines[line + side] < 0, 1);
            }
        }
    }
    int line = granule->pairs * 2;
    for (int four = 0; four < granule->fours; four++, line += 4) {
        int shown = 0;
        for (int index = 0; index < 4; index++) {
            shown = shown << 1 | numbers[line + index];
        }
        if (granule->second_fours) {
            sound_bits(out, (uint32_t)(15 - shown), 4);
        } else {
            sound_bits(out, mp3_fours[shown] & 0xFF, mp3_fours[shown] >> 8);
        }
        for (int index = 0; index < 4; index++) {
            if (numbers[line + index] != 0) {
                sound_bits(out, lines[line + index] < 0, 1);
            }
        }
    }
}

// ----- Frames -------------------------------------------------------------------------

// The size in bytes of a frame, without the byte some have more.
static int mp3_frame_size(const Mp3 *mp3, int rate, int bitrate) {
    return (mp3->first_version ? 144000 : 72000) * bitrate / rate;
}

static void mp3_header(const Mp3 *mp3, SoundBits *out, int bitrate_index, int more, bool middle) {
    sound_bits(out, 0x7FF, 11);
    sound_bits(out, mp3->rate_index < 3 ? 3 : mp3->rate_index < 6 ? 2 : 0, 2);
    sound_bits(out, 1, 2);  // layer III
    sound_bits(out, 1, 1);  // no checksum
    sound_bits(out, (uint32_t)bitrate_index + 1, 4);
    sound_bits(out, (uint32_t)mp3->rate_index % 3, 2);
    sound_bits(out, (uint32_t)more, 1);
    sound_bits(out, 0, 1);
    // One channel, or two, each its own or their middle and difference.
    sound_bits(out, mp3->channels == 1 ? 3 : 1, 2);
    sound_bits(out, middle ? 2 : 0, 2);
    sound_bits(out, 0, 4);
}

// A silent frame at the start that says how long the file is, and how many
// samples to leave out at both ends: players then neither add a silence nor
// guess the length. ("Info", as the LAME encoder began it.)
static void mp3_first_frame(const Mp3 *mp3, SoundBits *out, int side, int bitrate_index,
                            uint32_t frames, uint32_t bytes, int before, int after) {
    // `out` starts with the whole frame, in zeros but for its header.
    unsigned char *at = out->bytes + 4 + side;
    memcpy(at, "Info\0\0\0\x0F", 8);
    for (int byte = 0; byte < 4; byte++) {
        at[8 + byte] = (unsigned char)(frames >> (24 - 8 * byte));
        at[12 + byte] = (unsigned char)(bytes >> (24 - 8 * byte));
    }
    for (int index = 0; index < 100; index++) {
        at[16 + index] = (unsigned char)(index * 256 / 100);
    }
    // Players (ffmpeg's code, so browsers too) read what to leave out only
    // under the name of an encoder they know.
    memcpy(at + 120, "LAME", 4);
    at[129] = 1;  // the same size for each frame
    int bitrate = mp3_bitrates[!mp3->first_version][bitrate_index];
    at[140] = (unsigned char)(bitrate < 255 ? bitrate : 255);
    at[141] = (unsigned char)(before >> 4);
    at[142] = (unsigned char)(before << 4 | after >> 8);
    at[143] = (unsigned char)after;
    for (int byte = 0; byte < 4; byte++) {
        at[148 + byte] = (unsigned char)(bytes >> (24 - 8 * byte));
    }
    uint32_t crc = 0;
    for (const unsigned char *byte = out->bytes; byte < at + 154; byte++) {
        crc ^= *byte;
        for (int bit = 0; bit < 8; bit++) {
            crc = crc & 1 ? crc >> 1 ^ 0xA001 : crc >> 1;
        }
    }
    at[154] = (unsigned char)(crc >> 8);
    at[155] = (unsigned char)crc;
}

// What a frame says of its granules, before what they hold.
static void mp3_write_side(const Mp3 *mp3, SoundBits *out, Mp3Granule *granules[2][2],
                           int lengths[2][2], int back) {
    bool first = mp3->first_version;
    sound_bits(out, (uint32_t)back, first ? 9 : 8);
    // Private bits, and for MPEG-1 whether scale factors are used again.
    sound_bits(out, 0, first ? (mp3->channels == 1 ? 9 : 11) : mp3->channels);
    for (int part = 0; part < mp3->granules; part++) {
        for (int channel = 0; channel < mp3->channels; channel++) {
            const Mp3Granule *granule = granules[part][channel];
            sound_bits(out, (uint32_t)lengths[part][channel], 12);
            sound_bits(out, (uint32_t)granule->pairs, 9);
            sound_bits(out, (uint32_t)granule->gain, 8);
            sound_bits(out, (uint32_t)granule->compress, first ? 4 : 9);
            sound_bits(out, granule->type != 0, 1);
            if (granule->type != 0) {
                sound_bits(out, (uint32_t)granule->type, 2);
                sound_bits(out, 0, 1);
                sound_bits(out, (uint32_t)granule->tables[0], 5);
                sound_bits(out, (uint32_t)granule->tables[1], 5);
                for (int window = 0; window < 3; window++) {
                    sound_bits(out, (uint32_t)granule->window_gain[window], 3);
                }
            } else {
                for (int region = 0; region < 3; region++) {
                    sound_bits(out, (uint32_t)granule->tables[region], 5);
                }
                sound_bits(out, (uint32_t)granule->regions[0], 4);
                sound_bits(out, (uint32_t)granule->regions[1], 3);
            }
            if (first) {
                sound_bits(out, (uint32_t)granule->raised, 1);
            }
            sound_bits(out, (uint32_t)granule->factor_scale, 1);
            sound_bits(out, granule->second_fours, 1);
        }
    }
}

// Reads the next granule, and works out the lines of the one before it and
// the noise they may have. Two channels are also taken as their middle and
// difference, which are smaller when they are alike; gives how much smaller
// (below 0: larger).
static float mp3_read_granule(Mp3 *mp3, const SoundSamples *samples, int64_t from, int64_t total,
                              int part) {
    for (int channel = 0; channel < mp3->channels; channel++) {
        memmove(mp3->split[channel][0], mp3->split[channel][1], 2 * sizeof mp3->split[channel][0]);
        mp3_split(mp3, samples, from, total, channel, mp3->split[channel][2]);
    }
    mp3_listen(mp3);
    bool after_short = mp3->last_type == MP3_SHORT;
    int type = mp3->sudden[0] || (mp3->sudden[1] && after_short) ? MP3_SHORT
               : mp3->sudden[1]                                  ? 1
               : after_short                                     ? 3
                                                                 : 0;
    mp3->last_type = type;
    Mp3Granule *apart = mp3->parts[part], *joined = mp3->joined[part];
    float saved = 0;
    for (int channel = 0; channel < mp3->channels; channel++) {
        apart[channel].type = type;
        mp3_lines(mp3, mp3->split[channel][0], mp3->split[channel][1], &apart[channel]);
        mp3_measure(&apart[channel]);
        mp3_allowed(&apart[channel]);
        saved += mp3_weight(&apart[channel]);
    }
    if (mp3->channels == 1) {
        return 0;
    }
    for (int line = 0; line < MP3_LINES; line++) {
        float left = apart[0].lines[line], right = apart[1].lines[line];
        joined[0].lines[line] = (left + right) * 0.70710678f;
        joined[1].lines[line] = (left - right) * 0.70710678f;
    }
    for (int channel = 0; channel < 2; channel++) {
        Mp3Granule *granule = &joined[channel];
        granule->type = type;
        granule->bands = apart[0].bands;
        mp3_measure(granule);
        // The noise of each goes to both channels.
        for (int band = 0; band < granule->bands->count; band++) {
            granule->allowed[band] = fminf(apart[0].allowed[band], apart[1].allowed[band]);
        }
        saved -= mp3_weight(granule);
    }
    return saved;
}

// `length` samples as an MP3 file of about `bitrate` thousand bits a second.
// The library checked that MP3 has the rate and the channels.
static void sound_mp3(SoundBits *out, const SoundSamples *samples, int64_t length, int rate, int channels,
                      int bitrate) {
    Mp3 *mp3 = calloc(1, sizeof *mp3);
    if (mp3 == NULL) {
        out_of_memory();
    }
    bool first_version = rate >= 32000;
    const int *bitrates = mp3_bitrates[!first_version];
    int bitrate_index = 0;
    for (int index = 1; index < 14; index++) {
        if (abs(bitrates[index] - bitrate) < abs(bitrates[bitrate_index] - bitrate)) {
            bitrate_index = index;
        }
    }
    mp3_prepare(mp3, rate, channels, bitrates[bitrate_index]);
    int64_t total = length / channels;
    int frame_samples = mp3->granules * MP3_LINES;
    // A decoder gives the samples back late: 528 for this encoder's filters
    // and transform, and 529 for its own.
    const int before = 528;
    int64_t frames = (total + before + 529 + frame_samples - 1) / frame_samples;
    int side = first_version ? (channels == 1 ? 17 : 32) : (channels == 1 ? 9 : 17);

    // The first frame has at least the room for what it says.
    int info_index = bitrate_index;
    while (mp3_frame_size(mp3, rate, bitrates[info_index]) < 4 + side + 156) {
        info_index++;
    }
    int info_size = mp3_frame_size(mp3, rate, bitrates[info_index]);
    mp3_header(mp3, out, info_index, 0, false);
    while (out->length < (size_t)info_size) {
        sound_bits(out, 0, 8);
    }

    // What the granules hold goes to `data`, and what the frames say of them
    // to `heads`. Then each frame gets the next piece of `data`, which may
    // start with granules of later frames, using room this one leaves.
    SoundBits heads = {0}, data = {0};
    int64_t rooms = 0;  // of the frames so far, in bytes
    int bytes = mp3_frame_size(mp3, rate, bitrates[bitrate_index]);
    int remainder = (first_version ? 144000 : 72000) * bitrates[bitrate_index] % rate;
    // How many bytes back a frame's data can start: what its header can
    // say, and what decoders have room for.
    int farthest = first_version ? 511 : 255;
    farthest = 960 - bytes - 1 < farthest ? 960 - bytes - 1 : farthest;
    farthest = farthest < 0 ? 0 : farthest;

    for (int channel = 0; channel < channels; channel++) {
        mp3_split(mp3, samples, 0, total, channel, mp3->split[channel][2]);
    }
    mp3_listen(mp3);
    int64_t read = MP3_LINES;
    int carried = 0;
    for (int64_t frame = 0; frame < frames; frame++) {
        carried += remainder;
        int more = carried >= rate;
        carried -= more ? rate : 0;
        float saved = 0;
        for (int part = 0; part < mp3->granules; part++) {
            saved += mp3_read_granule(mp3, samples, read, total, part);
            read += MP3_LINES;
        }
        Mp3Granule *granules[2][2];
        int wanted = 0, lengths[2][2] = {{0}};
        for (int part = 0; part < mp3->granules; part++) {
            for (int channel = 0; channel < channels; channel++) {
                Mp3Granule *granule =
                    saved > 0 ? &mp3->joined[part][channel] : &mp3->parts[part][channel];
                granules[part][channel] = granule;
                mp3_plan(mp3, granule);
                int bits = mp3_count(mp3, granule);
                granule->wanted = bits < 8000 ? bits : 8000;
                wanted += granule->wanted;
            }
        }
        // At most what is there, keeping some for a harder moment; at least
        // what later frames could not use.
        int room = bytes + more - 4 - side;
        int back = (int)(rooms - (int64_t)data.length);
        int most = (room + back * 3 / 4) * 8;
        int least = (room + back - farthest) * 8;
        int left = wanted > most ? most : wanted < least ? least : wanted;
        bool finer = left > wanted;
        int shares = mp3->granules * channels;
        mp3_header(mp3, &heads, bitrate_index, more, saved > 0);
        for (int part = 0; part < mp3->granules; part++) {
            for (int channel = 0; channel < channels; channel++) {
                Mp3Granule *granule = granules[part][channel];
                int share = wanted > 0 ? (int)((int64_t)left * granule->wanted / wanted)
                                       : left / shares;
                int bits = mp3_fit(mp3, granule, share < 4095 ? share : 4095, finer);
                wanted -= granule->wanted;
                left -= bits;
                shares--;
                lengths[part][channel] = bits;
                mp3_write_granule(mp3, &data, granule);
            }
        }
        mp3_write_side(mp3, &heads, granules, lengths, back);
        sound_bits_align(&data);
        rooms += room;
        while ((int64_t)data.length < rooms - farthest || (frame == frames - 1 && (int64_t)data.length < rooms)) {
            sound_bits(&data, 0, 8);
        }
    }

    size_t head = 0, taken = 0;
    carried = 0;
    for (int64_t frame = 0; frame < frames; frame++) {
        carried += remainder;
        int more = carried >= rate;
        carried -= more ? rate : 0;
        for (int index = 0; index < 4 + side; index++) {
            sound_bits(out, heads.bytes[head++], 8);
        }
        for (int index = 0; index < bytes + more - 4 - side; index++) {
            sound_bits(out, data.bytes[taken++], 8);
        }
    }
    mp3_first_frame(mp3, out, side, info_index, (uint32_t)frames, (uint32_t)out->length, before,
                    (int)(frames * frame_samples - total - before));
    free(heads.bytes);
    free(data.bytes);
    free(mp3);
}
