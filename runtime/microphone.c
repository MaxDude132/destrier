// The microphone: `record` and `stop_recording` of an app (graphics.c), and
// the `sound` module's `record`, for programs. Everything recorded is one
// channel of 16-bit samples, 44,100 a second, given as a WAV file.
//
// SDL3's audio records, loaded when it is first asked for. Its stream keeps
// what it hears until the end, where it is read at once: no thread of ours
// follows it. Opening the microphone may wait for the person's leave
// (Android) or for the device, so an app opens it on a thread of its own.
//
// With DESTRIER_MICROPHONE_CAPTURE set to a path, nothing is opened: that
// WAV file is what is heard. Tests use it.

#define MICROPHONE_RATE 44100

#ifdef DESTRIER_GRAPHICS
static void *microphone_library(void) {
    static const char *const names[] = {"libSDL3.so.0", "libSDL3.so", "libSDL3.0.dylib",
                                        "libSDL3.dylib", "SDL3.dll", "SDL3.framework/SDL3", NULL};
    return graphics_open(names);
}
#else
static void *sound_open_sdl(void);

static void *microphone_library(void) {
    return sound_open_sdl();
}
#endif

static struct {
    bool (*InitSubSystem)(uint32_t flags);
    const char *(*GetError)(void);
    void *(*OpenAudioDeviceStream)(uint32_t device, const void *spec, void *callback, void *data);
    bool (*ResumeAudioStreamDevice)(void *stream);
    bool (*PauseAudioStreamDevice)(void *stream);
    bool (*FlushAudioStream)(void *stream);
    int (*GetAudioStreamAvailable)(void *stream);
    int (*GetAudioStreamData)(void *stream, void *data, int length);
    void (*DestroyAudioStream)(void *stream);
    const char *(*GetHint)(const char *name);
    bool (*SetHint)(const char *name, const char *value);
} microphone_sdl;

// The runtime's answer when the microphone cannot be used: a problem of
// `DeviceProblem`, a line end, and the message.
static void microphone_fails(char *problem, size_t size, const char *name, const char *message) {
    snprintf(problem, size, "%s\n%s", name, message);
}

static bool microphone_load(char *problem, size_t size) {
    if (microphone_sdl.OpenAudioDeviceStream != NULL) {
        return true;
    }
    void *library = microphone_library();
    if (library == NULL) {
        microphone_fails(problem, size, "unavailable",
                         "cannot load SDL3 (libSDL3): install it" DESTRIER_BREW("sdl3")
                         ", or set DESTRIER_GRAPHICS_LIBRARIES to the folder that holds it");
        return false;
    }
    *(void **)&microphone_sdl.InitSubSystem = dlsym(library, "SDL_InitSubSystem");
    *(void **)&microphone_sdl.GetError = dlsym(library, "SDL_GetError");
    *(void **)&microphone_sdl.ResumeAudioStreamDevice =
        dlsym(library, "SDL_ResumeAudioStreamDevice");
    *(void **)&microphone_sdl.PauseAudioStreamDevice = dlsym(library, "SDL_PauseAudioStreamDevice");
    *(void **)&microphone_sdl.FlushAudioStream = dlsym(library, "SDL_FlushAudioStream");
    *(void **)&microphone_sdl.GetAudioStreamAvailable =
        dlsym(library, "SDL_GetAudioStreamAvailable");
    *(void **)&microphone_sdl.GetAudioStreamData = dlsym(library, "SDL_GetAudioStreamData");
    *(void **)&microphone_sdl.DestroyAudioStream = dlsym(library, "SDL_DestroyAudioStream");
    *(void **)&microphone_sdl.GetHint = dlsym(library, "SDL_GetHint");
    *(void **)&microphone_sdl.SetHint = dlsym(library, "SDL_SetHint");
    void *open = dlsym(library, "SDL_OpenAudioDeviceStream");
    if (microphone_sdl.InitSubSystem == NULL || microphone_sdl.GetError == NULL ||
        microphone_sdl.ResumeAudioStreamDevice == NULL ||
        microphone_sdl.PauseAudioStreamDevice == NULL || microphone_sdl.FlushAudioStream == NULL ||
        microphone_sdl.GetAudioStreamAvailable == NULL ||
        microphone_sdl.GetAudioStreamData == NULL || microphone_sdl.DestroyAudioStream == NULL ||
        microphone_sdl.GetHint == NULL || microphone_sdl.SetHint == NULL || open == NULL) {
        microphone_fails(problem, size, "unavailable", "this SDL3 lacks its audio functions");
        return false;
    }
    if (!microphone_sdl.InitSubSystem(0x10u /* SDL_INIT_AUDIO */)) {
        microphone_fails(problem, size, "unavailable", microphone_sdl.GetError());
        return false;
    }
    *(void **)&microphone_sdl.OpenAudioDeviceStream = open;
    return true;
}

// The stream of a microphone that is being heard, or NULL and `problem`.
static void *microphone_open(char *problem, size_t size) {
    struct {
        int format;
        int channels;
        int rate;
    } spec = {0x8010 /* SDL_AUDIO_S16LE */, 1, MICROPHONE_RATE};
    void *stream = microphone_sdl.OpenAudioDeviceStream(0xFFFFFFFEu /* default recording */, &spec,
                                                        NULL, NULL);
    if (stream != NULL && microphone_sdl.ResumeAudioStreamDevice(stream)) {
        return stream;
    }
    const char *message = microphone_sdl.GetError();
    bool refused = strstr(message, "permission") != NULL;
    microphone_fails(problem, size, refused ? "denied" : "unavailable",
                     message[0] != '\0' ? message : "there is no microphone");
    if (stream != NULL) {
        microphone_sdl.DestroyAudioStream(stream);
    }
    return NULL;
}

static void microphone_little(char *at, uint32_t value, int size) {
    for (int byte = 0; byte < size; byte++) {
        at[byte] = (char)(value >> (8 * byte));
    }
}

// Ends `stream`: what it heard, as a WAV file to free, of `length` bytes.
static char *microphone_close(void *stream, size_t *length) {
    microphone_sdl.PauseAudioStreamDevice(stream);
    microphone_sdl.FlushAudioStream(stream);
    size_t held = 44, room = 1 << 16;
    char *wav = malloc(room);
    for (;;) {
        if (room - held < 1 << 15) {
            room *= 2;
            wav = realloc(wav, room);
        }
        int read = microphone_sdl.GetAudioStreamData(stream, wav + held, 1 << 15);
        if (read <= 0) {
            break;
        }
        held += (size_t)read;
    }
    microphone_sdl.DestroyAudioStream(stream);
    uint32_t data = (uint32_t)(held - 44);
    memcpy(wav, "RIFF....WAVEfmt ", 16);
    microphone_little(wav + 4, data + 36, 4);
    microphone_little(wav + 16, 16, 4);
    microphone_little(wav + 20, 1, 2);
    microphone_little(wav + 22, 1, 2);
    microphone_little(wav + 24, MICROPHONE_RATE, 4);
    microphone_little(wav + 28, MICROPHONE_RATE * 2, 4);
    microphone_little(wav + 32, 2, 2);
    microphone_little(wav + 34, 16, 2);
    memcpy(wav + 36, "data", 4);
    microphone_little(wav + 40, data, 4);
    *length = held;
    return wav;
}

// The file that stands for the microphone in a test, to free: false when
// there is none.
static bool microphone_captured(char **wav, size_t *length) {
    const char *path = getenv("DESTRIER_MICROPHONE_CAPTURE");
    if (path == NULL || path[0] == '\0') {
        return false;
    }
    FILE *file = fopen(path, "rb");
    if (file == NULL) {
        return false;
    }
    fseek(file, 0, SEEK_END);
    long size = ftell(file);
    fseek(file, 0, SEEK_SET);
    *wav = malloc((size_t)(size > 0 ? size : 0) + 1);
    *length = size > 0 ? fread(*wav, 1, (size_t)size, file) : 0;
    fclose(file);
    return true;
}

#ifdef DESTRIER_GRAPHICS

// The recording of an app: one at a time.
static struct {
    pthread_mutex_t lock;
    // The number `record` waits under, 0 when nothing is recorded.
    long long number;
    void *stream;
    // `stop_recording` came while the microphone was opening.
    bool stopping;
    // SDL's kind of sound before the recording (iOS), to put back.
    char *category;
} microphone = {.lock = PTHREAD_MUTEX_INITIALIZER};

// Answers `record` number `number` with `text`, the lines after "0".
static void microphone_answer(long long number, const char *text) {
    char *event = malloc(strlen(text) + 64);
    sprintf(event, "recorded\n%lld\n0\n%s", number, text);
    graphics_device_answer(event);
}

static void microphone_give(long long number, const char *wav, size_t length) {
    String *raw = destrier_string_new(wav, (int64_t)length);
    String *encoded = destrier_bytes_to_base64(raw, 0);
    destrier_release(raw);
    char *event = malloc((size_t)encoded->length + 64);
    int head = sprintf(event, "recorded\n%lld\n1\n", number);
    memcpy(event + head, encoded->bytes, (size_t)encoded->length);
    event[head + (int)encoded->length] = '\0';
    destrier_release(encoded);
    graphics_device_answer(event);
}

// Ends the recording and answers with it. Under the lock, which it frees.
static void microphone_finish(void) {
    long long number = microphone.number;
    void *stream = microphone.stream;
    char *category = microphone.category;
    microphone.number = 0;
    microphone.stream = NULL;
    microphone.stopping = false;
    microphone.category = NULL;
    size_t length = 0;
    char *wav = microphone_close(stream, &length);
    if (category != NULL) {
        microphone_sdl.SetHint("SDL_AUDIO_CATEGORY", category);
        free(category);
    }
    pthread_mutex_unlock(&microphone.lock);
    microphone_give(number, wav, length);
    free(wav);
}

static void *microphone_thread(void *data) {
    (void)data;
    char problem[512];
    void *stream = microphone_open(problem, sizeof problem);
    pthread_mutex_lock(&microphone.lock);
    if (stream == NULL) {
        long long number = microphone.number;
        microphone.number = 0;
        microphone.stopping = false;
        free(microphone.category);
        microphone.category = NULL;
        pthread_mutex_unlock(&microphone.lock);
        microphone_answer(number, problem);
        return NULL;
    }
    microphone.stream = stream;
    if (microphone.stopping) {
        microphone_finish();
        return NULL;
    }
    pthread_mutex_unlock(&microphone.lock);
    return NULL;
}

// Whether the app may ask for the microphone at all; answers `number` when
// it may not. The system ends an app that asks without a reason.
static bool microphone_allowed(long long number) {
#ifdef __APPLE__
    // (Not graphics_ios_declares: a macOS app is asked too, but a program
    // run from a terminal has no bundle, and the terminal's leave counts.)
    void *objc = dlopen("/usr/lib/libobjc.A.dylib", RTLD_NOW | RTLD_GLOBAL);
    void *(*get_class)(const char *) = NULL;
    void *(*selector)(const char *) = NULL;
    void *send = NULL;
    if (objc != NULL) {
        *(void **)&get_class = dlsym(objc, "objc_getClass");
        *(void **)&selector = dlsym(objc, "sel_registerName");
        send = dlsym(objc, "objc_msgSend");
    }
    if (get_class == NULL || selector == NULL || send == NULL || get_class("NSBundle") == NULL) {
        return true;
    }
    typedef void *(*Ask)(void *, void *);
    typedef void *(*AskOf)(void *, void *, void *);
    typedef void *(*AskText)(void *, void *, const char *);
    void *bundle = ((Ask)send)(get_class("NSBundle"), selector("mainBundle"));
    void *named = ((Ask)send)(bundle, selector("bundleIdentifier"));
    void *key = ((AskText)send)(get_class("NSString"), selector("stringWithUTF8String:"),
                                "NSMicrophoneUsageDescription");
    void *reason = ((AskOf)send)(bundle, selector("objectForInfoDictionaryKey:"), key);
    if (named != NULL && reason == NULL) {
        microphone_answer(number, "denied\nthe app gives no reason to use the microphone: add "
                                  "`microphone_reason` to `[bundle]`");
        return false;
    }
#ifdef DESTRIER_IOS
    // Refused before: iOS would record silence. (AVAudioSessionRecordPermissionDenied.)
    void *session = get_class("AVAudioSession") != NULL
                        ? ((Ask)send)(get_class("AVAudioSession"), selector("sharedInstance"))
                        : NULL;
    if (session != NULL && (uintptr_t)((Ask)send)(session, selector("recordPermission")) ==
                               0x64656E79 /* 'deny' */) {
        microphone_answer(number, "denied\nthe person did not allow the microphone");
        return false;
    }
#endif
#endif
    (void)number;
    return true;
}

// `record`: hears the microphone until `stop_recording`, then answers
// `number`.
static void graphics_record(long long number) {
    if (graphics_phone_captured("record")) {
        pthread_mutex_lock(&microphone.lock);
        long long before = microphone.number;
        if (before == 0) {
            microphone.number = number;
        }
        pthread_mutex_unlock(&microphone.lock);
        if (before != 0) {
            microphone_answer(number, "failed\nthe microphone is recording already");
        }
        return;
    }
    if (!microphone_allowed(number)) {
        return;
    }
    char problem[512];
    if (!microphone_load(problem, sizeof problem)) {
        microphone_answer(number, problem);
        return;
    }
    pthread_mutex_lock(&microphone.lock);
    if (microphone.number != 0) {
        pthread_mutex_unlock(&microphone.lock);
        microphone_answer(number, "failed\nthe microphone is recording already");
        return;
    }
    microphone.number = number;
    // On iOS, an app that said what its sound is (`sound_role`) can only
    // play: until the end of the recording, it does both.
    const char *category = microphone_sdl.GetHint("SDL_AUDIO_CATEGORY");
    if (category != NULL) {
        microphone.category = strdup(category);
        microphone_sdl.SetHint("SDL_AUDIO_CATEGORY", "playandrecord");
    }
    pthread_mutex_unlock(&microphone.lock);
    pthread_t thread;
    pthread_attr_t attributes;
    pthread_attr_init(&attributes);
    pthread_attr_setdetachstate(&attributes, PTHREAD_CREATE_DETACHED);
    if (pthread_create(&thread, &attributes, microphone_thread, NULL) != 0) {
        microphone_thread(NULL);
    }
    pthread_attr_destroy(&attributes);
}

// `stop_recording`: `record` gets its answer. Nothing without a recording.
static void graphics_stop_recording(void) {
    bool captured = graphics_phone_captured("stop_recording");
    pthread_mutex_lock(&microphone.lock);
    if (captured && microphone.number != 0) {
        long long number = microphone.number;
        microphone.number = 0;
        pthread_mutex_unlock(&microphone.lock);
        char *wav = NULL;
        size_t length = 0;
        if (microphone_captured(&wav, &length)) {
            microphone_give(number, wav, length);
            free(wav);
        } else {
            microphone_answer(number, "unavailable\nno microphone in a capture");
        }
        return;
    }
    if (microphone.stream != NULL) {
        microphone_finish();
        return;
    }
    microphone.stopping = microphone.number != 0;
    pthread_mutex_unlock(&microphone.lock);
}

#endif

#ifdef DESTRIER_SOUND_PLAYER

// The `sound` module's `record`: `seconds` of the microphone as a WAV file,
// or the problem's words (which never start like one).
String *destrier_sound_record(double seconds) {
    char *wav = NULL;
    size_t length = 0;
    if (microphone_captured(&wav, &length)) {
        String *given = destrier_string_new(wav, (int64_t)length);
        free(wav);
        return given;
    }
    char problem[512];
    void *stream = microphone_load(problem, sizeof problem)
                       ? microphone_open(problem, sizeof problem)
                       : NULL;
    if (stream == NULL) {
        const char *message = strchr(problem, '\n') + 1;
        return destrier_string_new(message, (int64_t)strlen(message));
    }
    // Until so many samples came: the device takes a moment to start. One
    // that gives nothing for long is not waited for.
    int64_t wanted = (int64_t)(seconds * MICROPHONE_RATE) * 2;
    double waited = 0;
    while (microphone_sdl.GetAudioStreamAvailable(stream) < wanted && waited < seconds + 5) {
        struct timespec pause = {0, 10 * 1000 * 1000};
        nanosleep(&pause, NULL);
        waited += 0.01;
    }
    wav = microphone_close(stream, &length);
    if ((int64_t)length - 44 > wanted) {
        length = (size_t)wanted + 44;
        microphone_little(wav + 4, (uint32_t)wanted + 36, 4);
        microphone_little(wav + 40, (uint32_t)wanted, 4);
    }
    String *given = destrier_string_new(wav, (int64_t)length);
    free(wav);
    return given;
}

#endif
