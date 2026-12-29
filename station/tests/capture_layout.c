/* Раскладка каналов захвата: между микрофонами и динамиком бывают неиспользуемые каналы (Мини 1). */
#define main jarvis_vqe_main
#include "../jarvis_vqe.c"
#undef main

static unsigned int accepts; /* сколько каналов принимает карта */
static unsigned int asked[32], asked_n;
static int card, params;

static int f_open(snd_pcm_t **p, const char *n, int s, int m) { (void)n; (void)s; (void)m; *p = (snd_pcm_t *)&card; return 0; }
static int f_close(snd_pcm_t *p) { (void)p; return 0; }
static int f_malloc(snd_pcm_hw_params_t **h) { *h = (snd_pcm_hw_params_t *)&params; return 0; }
static void f_free(snd_pcm_hw_params_t *h) { (void)h; }
static int f_any(snd_pcm_t *p, snd_pcm_hw_params_t *h) { (void)p; (void)h; return 0; }
static int f_int(snd_pcm_t *p, snd_pcm_hw_params_t *h, int v) { (void)p; (void)h; (void)v; return 0; }
static int f_rate(snd_pcm_t *p, snd_pcm_hw_params_t *h, unsigned int *r, int *d) { (void)p; (void)h; (void)r; (void)d; return 0; }
static int f_channels(snd_pcm_t *p, snd_pcm_hw_params_t *h, unsigned int c) {
    (void)p; (void)h;
    if (asked_n < 32 && (!asked_n || asked[asked_n - 1] != c)) asked[asked_n++] = c;
    return c == accepts ? 0 : -22;
}
static int f_period(snd_pcm_t *p, snd_pcm_hw_params_t *h, snd_pcm_uframes_t *v, int *d) { (void)p; (void)h; (void)v; (void)d; return 0; }
static int f_buf(snd_pcm_t *p, snd_pcm_hw_params_t *h, snd_pcm_uframes_t *v) { (void)p; (void)h; (void)v; return 0; }
static int f_prepare(snd_pcm_t *p) { (void)p; return 0; }
static const char *f_err(int rc) { (void)rc; return "нет"; }
static snd_pcm_sframes_t f_readi(snd_pcm_t *p, void *buf, snd_pcm_uframes_t n) {
    (void)p;
    int16_t *out = buf;
    for (unsigned long i = 0; i < (unsigned long)n * accepts; i++) out[i] = (int16_t)(i * 37);
    return (snd_pcm_sframes_t)n;
}

static int bad;
static void eq(const char *what, unsigned int got, unsigned int want) {
    if (got != want) { printf("capture_layout: %s: %u вместо %u\n", what, got, want); bad = 1; }
}

static void config(const char *extra) {
    char path[] = "/tmp/quasar-XXXXXX";
    int fd = mkstemp(path);
    char text[512];
    int n = snprintf(text, sizeof(text), "{\"audiod\":{\"audioDevice\":{\"deviceName\":\"dmicarray\",\"inRate\":48000,"
                     "\"micChannels\":4,%s\"spkChannels\":2,\"sampleSize\":2,\"periodSize\":512}}}", extra);
    if (fd < 0 || write(fd, text, (size_t)n) != n) exit(2);
    close(fd);
    setenv("JARVIS_QUASAR_CFG", path, 1);
    memset(&profile, 0, sizeof(profile));
    read_audio_profile();
    unlink(path);
}

static unsigned int layout(unsigned int card_channels) {
    const char *used = NULL;
    unsigned int channels = 0;
    int format = 0;
    accepts = card_channels;
    asked_n = 0;
    if (!open_native_capture("dmicarray", 48000, 4, 2, 512, 0, &used, &channels, &format)) return 0;
    return channels;
}

int main(void) {
    alsa_open = f_open; alsa_nonblock = NULL; alsa_close = f_close;
    alsa_hw_malloc = f_malloc; alsa_hw_free = f_free; alsa_hw_any = f_any;
    alsa_hw_set_access = f_int; alsa_hw_set_format = f_int; alsa_hw_set_rate_near = f_rate;
    alsa_hw_set_channels = f_channels; alsa_hw_set_period_near = f_period; alsa_hw_set_buf_near = f_buf;
    alsa_hw = f_any; alsa_prepare = f_prepare; alsa_readi = f_readi; alsa_strerror = f_err;

    config("\"micUnknownChannels\":2,");
    eq("Мини 1, каналов", layout(8), 8);
    eq("Мини 1, динамик начинается с канала", speaker_offset(8, 4, 2), 6);
    eq("Мини 1, карта берёт только 6 каналов", layout(6), 6);
    eq("узкая раскладка, динамик начинается с канала", speaker_offset(6, 4, 2), 4);
    eq("буфер под самую широкую раскладку", wide_channels(4, 2), 8);
    eq("каналов динамика", speaker_count(8, 4, 2), 2);

    config("");
    eq("Лайт, каналов", layout(6), 6);
    eq("Лайт, лишних попыток открыть нет", asked_n, 1);
    eq("Лайт, динамик начинается с канала", speaker_offset(6, 4, 2), 4);
    eq("Лайт, каналов динамика", speaker_count(6, 4, 2), 2);
    eq("только микрофоны", speaker_count(4, 4, 2), 0);
    if (!bad) puts("capture_layout: ok");
    return bad;
}
