// Поддельная libtflite для проверки jarvis-bio: модель — текстовый файл.
//   "body"      — вход [1,20,80], выход [1,20,128];  "body64" — вход [1,20,64], звук ей нужен другой
//   "head <N>"  — выход [1,N], слепок из N чисел;    "old" — операции этой библиотеке не знакомы
//   "big"       — памяти не хватило
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct { int dims[3]; float *data; } Tensor;
typedef struct { char text[32]; } Model;
typedef struct { Tensor in, result; int big; } Interp;

static size_t count(const Tensor *t) { return (size_t)t->dims[0] * (size_t)t->dims[1] * (size_t)t->dims[2]; }
static void shape(Tensor *t, int a, int b, int c) {
    t->dims[0] = a; t->dims[1] = b; t->dims[2] = c;
    t->data = calloc(count(t), sizeof(float));
}
void *TfLiteModelCreateFromFile(const char *path) {
    FILE *f = fopen(path, "r");
    if (!f) return NULL;
    Model *m = calloc(1, sizeof(*m));
    if (!fgets(m->text, sizeof(m->text), f)) m->text[0] = 0;
    fclose(f);
    return m;
}
void TfLiteModelDelete(void *m) { free(m); }
void *TfLiteInterpreterOptionsCreate(void) { return malloc(1); }
void TfLiteInterpreterOptionsSetNumThreads(void *o, int32_t n) { (void)o; (void)n; }
void TfLiteInterpreterOptionsDelete(void *o) { free(o); }
void *TfLiteCustomOpResolverCreate(const char *tag) { (void)tag; return malloc(1); }
void TfLiteCustomOpResolverDelete(void *r) { free(r); }
void *TfLiteInterpreterCreate(void *m, void *o) {
    (void)o;
    const char *text = ((Model *)m)->text;
    if (strncmp(text, "old", 3) == 0) {
        printf("ERROR: Didn't find op for builtin opcode 'SPLIT_V' version '1'.\n");
        fflush(stdout);
        return NULL;
    }
    Interp *i = calloc(1, sizeof(*i));
    i->big = strncmp(text, "big", 3) == 0;
    int size = 0;
    if (sscanf(text, "head %d", &size) == 1) { shape(&i->in, 1, 1, 128); shape(&i->result, 1, 1, size); }
    else { shape(&i->in, 1, 20, strncmp(text, "body64", 6) == 0 ? 64 : 80); shape(&i->result, 1, 20, 128); }
    return i;
}
void *TfLiteInterpreterCreateWithCustomResolver(void *m, void *r, void *o) { (void)r; return TfLiteInterpreterCreate(m, o); }
void TfLiteInterpreterDelete(void *v) { Interp *i = v; free(i->in.data); free(i->result.data); free(i); }
int TfLiteInterpreterAllocateTensors(void *v) { return ((Interp *)v)->big; }
int TfLiteInterpreterResizeInputTensor(void *v, int32_t n, const int32_t *d, int32_t c) { (void)v; (void)n; (void)d; (void)c; return 1; }
int TfLiteInterpreterInvoke(void *v) {
    Interp *i = v;
    for (size_t k = 0; k < count(&i->result); k++) i->result.data[k] = (float)(k + 1) + i->in.data[k % count(&i->in)];
    return 0;
}
int32_t TfLiteInterpreterGetInputTensorCount(void *v) { (void)v; return 1; }
void *TfLiteInterpreterGetInputTensor(void *v, int32_t n) { (void)n; return &((Interp *)v)->in; }
int32_t TfLiteInterpreterGetOutputTensorCount(void *v) { (void)v; return 1; }
const void *TfLiteInterpreterGetOutputTensor(void *v, int32_t n) { (void)n; return &((Interp *)v)->result; }
int TfLiteTensorType(const void *t) { (void)t; return 1; }
int32_t TfLiteTensorNumDims(const void *t) { (void)t; return 3; }
int32_t TfLiteTensorDim(const void *t, int32_t d) { return ((const Tensor *)t)->dims[d]; }
size_t TfLiteTensorByteSize(const void *t) { return count(t) * sizeof(float); }
int TfLiteTensorCopyFromBuffer(void *t, const void *b, size_t n) { memcpy(((Tensor *)t)->data, b, n); return 0; }
int TfLiteTensorCopyToBuffer(const void *t, void *b, size_t n) { memcpy(b, ((const Tensor *)t)->data, n); return 0; }
